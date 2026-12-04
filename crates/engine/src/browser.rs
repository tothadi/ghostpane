//! CEF client for one off-screen browser: paint buffer, page state, JSON and HTML capture, and
//! events (loading, captures) reported to the owner through a channel.
//!
//! Render and load callbacks run on the CEF UI thread, which is the main thread here (external
//! message pump), so their state lives in `Rc`/`Cell`. Network callbacks run on the IO thread and use
//! `Arc<Mutex<_>>`.

use crate::display::{CHROME_TOOLBAR_HEIGHT, Display, window_rect};
use cef::*;
use std::cell::{Cell, RefCell};
use std::os::raw::c_int;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// The owner's identifier for one browser (a tab), echoed in its events.
pub type BrowserKey = u32;

/// What a browser reports to its owner.
#[derive(Clone, Debug)]
pub enum EngineEvent {
    Loading { tab: BrowserKey, loading: bool },
    LoadEnd { tab: BrowserKey, status: i32, url: String },
    LoadError { tab: BrowserKey, code: String, text: String, url: String },
    /// A response was stored in the network store under `id`.
    Captured { tab: BrowserKey, id: usize, kind: CaptureKind, status: i32, bytes: usize, url: String },
    CaptureFailed { tab: BrowserKey, url: String },
    /// Result of an in-process DevTools call (see [`crate::devtools`]): `json` is the result object,
    /// or the error object when `ok` is false.
    DevToolsResult { tab: BrowserKey, id: i32, ok: bool, json: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureKind {
    Json,
    Html,
}

impl CaptureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CaptureKind::Json => "json",
            CaptureKind::Html => "html",
        }
    }
}

pub type EventSender = Sender<EngineEvent>;

/// Off-screen viewport in CSS pixels plus the device scale factor the page renders at.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

/// Latest painted frame: BGRA, `width * height * 4` bytes, physical pixels.
#[derive(Default)]
pub struct PaintFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// Incremented on every paint, so consumers can tell whether they are up to date.
    pub seq: u64,
}

/// Page state shared between CEF callbacks and the controller (UI thread only).
#[derive(Default)]
pub struct PageState {
    pub viewport: Cell<Option<Viewport>>,
    pub frame: RefCell<PaintFrame>,
    pub loading: Cell<bool>,
    /// A navigation was requested but CEF has not reported loading yet.
    pub nav_pending: Cell<bool>,
    pub closed: Cell<bool>,
    /// The page's title (`document.title`), as reported by CEF.
    pub title: RefCell<String>,
}

/// A captured response: JSON from any request, or the page's own HTML document.
pub struct Captured {
    pub id: usize,
    /// The tab whose page made the request.
    pub tab: BrowserKey,
    pub kind: CaptureKind,
    pub method: String,
    /// What made the request: `fetch/xhr`, `main frame`, `prefetch`, ... (see [`resource_type_name`]).
    pub resource_type: &'static str,
    /// Body bytes CEF reports as received from the network (or cache), for comparison with `body`.
    pub received: i64,
    pub url: String,
    pub status: i32,
    pub mime: String,
    pub body: Vec<u8>,
    pub truncated: bool,
}

pub type NetStore = Arc<Mutex<Vec<Captured>>>;

/// Bodies above this size are cut off (the page still receives the full body).
const MAX_BODY: usize = 16 * 1024 * 1024;

/// A request context (cookies, cache, local storage) persisted in `cache_dir`, which must be inside
/// the root cache directory given to [`crate::Engine::start`]. CEF initializes it asynchronously:
/// browsers can use it once `ready` turns true.
pub fn create_request_context(cache_dir: &Path, ready: Arc<AtomicBool>) -> Option<RequestContext> {
    let languages = crate::display::preferred_languages();
    let settings = RequestContextSettings {
        cache_path: CefString::from(cache_dir.to_string_lossy().as_ref()),
        persist_session_cookies: 1,
        accept_language_list: CefString::from(crate::display::accept_language_list(&languages).as_str()),
        ..Default::default()
    };
    let mut handler = ContextReady::new(ready);
    request_context_create_context(Some(&settings), Some(&mut handler))
}

wrap_request_context_handler! {
    struct ContextReady {
        ready: Arc<AtomicBool>,
    }

    // resource_request_handler keeps its generated None, which matches CEF's default.
    impl RequestContextHandler {
        fn on_request_context_initialized(&self, _request_context: Option<&mut RequestContext>) {
            self.ready.store(true, Ordering::Release);
        }
    }
}

/// Everything a new browser reports into: its page state, the session's network store and the
/// owner's event channel.
pub struct BrowserSinks {
    pub key: BrowserKey,
    pub page: std::rc::Rc<PageState>,
    pub net: NetStore,
    pub events: EventSender,
}

/// Creates an off-screen browser for `url` in `context` (the global context when `None`).
pub fn create_browser(
    url: &str,
    display: Display,
    sinks: BrowserSinks,
    context: Option<&mut RequestContext>,
) -> Option<Browser> {
    let window_info = WindowInfo {
        windowless_rendering_enabled: 1,
        ..Default::default()
    };
    let settings = BrowserSettings {
        // CEF's maximum for software OSR; Chrome ticks at the display rate (60 Hz or more).
        windowless_frame_rate: 60,
        // OSR defaults to a transparent background; Chrome paints opaque white.
        background_color: 0xFFFF_FFFF,
        ..Default::default()
    };
    let mut client = build_client(display, sinks);
    let browser = browser_host_create_browser_sync(
        Some(&window_info),
        Some(&mut client),
        Some(&CefString::from(url)),
        Some(&settings),
        None,
        context,
    )?;
    if let Some(host) = browser.host() {
        // Rendering never stops when no window is shown: hidden pages throttle timers and
        // report document.visibilityState = "hidden".
        host.was_hidden(0);
        host.set_focus(1);
    }
    Some(browser)
}

fn build_client(display: Display, sinks: BrowserSinks) -> Client {
    let BrowserSinks { key, page, net, events } = sinks;
    GpClient::new(
        GpRenderHandler::new(page.clone(), display),
        GpLoadHandler::new(page.clone(), key, events.clone()),
        GpDisplayHandler::new(page.clone()),
        GpLifeSpanHandler::new(page),
        GpRequestHandler::new(net, key, events),
    )
}

wrap_client! {
    struct GpClient {
        render: RenderHandler,
        load: LoadHandler,
        display: DisplayHandler,
        life_span: LifeSpanHandler,
        request: RequestHandler,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.request.clone())
        }
    }
}

wrap_render_handler! {
    struct GpRenderHandler {
        page: std::rc::Rc<PageState>,
        display: Display,
    }

    // The page is told it sits in a normal Chrome window on the real screen: without a root window
    // rectangle CEF reports outer size == inner size at (0,0), a well-known headless signal.
    impl RenderHandler {
        fn root_screen_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) -> c_int {
            let (Some(rect), Some(vp)) = (rect, self.page.viewport.get()) else {
                return 0;
            };
            let (x, y, width, height) = window_rect(&self.display, vp.width as i32, vp.height as i32);
            *rect = Rect { x, y, width, height };
            1
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let (Some(rect), Some(vp)) = (rect, self.page.viewport.get()) else {
                return;
            };
            let (x, y, _, _) = window_rect(&self.display, vp.width as i32, vp.height as i32);
            *rect = Rect {
                x,
                y: y + CHROME_TOOLBAR_HEIGHT,
                width: vp.width as c_int,
                height: vp.height as c_int,
            };
        }

        fn screen_point(
            &self,
            _browser: Option<&mut Browser>,
            view_x: c_int,
            view_y: c_int,
            screen_x: Option<&mut c_int>,
            screen_y: Option<&mut c_int>,
        ) -> c_int {
            let (Some(sx), Some(sy), Some(vp)) = (screen_x, screen_y, self.page.viewport.get()) else {
                return 0;
            };
            let (x, y, _, _) = window_rect(&self.display, vp.width as i32, vp.height as i32);
            *sx = x + view_x;
            *sy = y + CHROME_TOOLBAR_HEIGHT + view_y;
            1
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, screen_info: Option<&mut ScreenInfo>) -> c_int {
            let (Some(info), Some(vp)) = (screen_info, self.page.viewport.get()) else {
                return 0;
            };
            let d = &self.display;
            info.device_scale_factor = vp.scale;
            // CEF can't report an HDR or P3 color space, and Chrome only reports 30-bit depth together
            // with HDR, so report a consistent SDR display.
            info.depth = 24;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            info.rect = Rect { x: d.x, y: d.y, width: d.width, height: d.height };
            info.available_rect = Rect {
                x: d.avail_x,
                y: d.avail_y,
                width: d.avail_width,
                height: d.avail_height,
            };
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: c_int,
            height: c_int,
        ) {
            // Popup widgets (e.g. <select> dropdowns) are not composited yet (M2).
            if type_ != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let len = width as usize * height as usize * 4;
            // SAFETY: CEF guarantees `buffer` holds width * height BGRA pixels for this call.
            let pixels = unsafe { std::slice::from_raw_parts(buffer, len) };
            let mut frame = self.page.frame.borrow_mut();
            frame.width = width as u32;
            frame.height = height as u32;
            frame.bgra.clear();
            frame.bgra.extend_from_slice(pixels);
            frame.seq += 1;
        }
    }
}

wrap_load_handler! {
    struct GpLoadHandler {
        page: std::rc::Rc<PageState>,
        key: BrowserKey,
        events: EventSender,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: c_int,
            _can_go_back: c_int,
            _can_go_forward: c_int,
        ) {
            let loading = is_loading != 0;
            self.page.loading.set(loading);
            if loading {
                self.page.nav_pending.set(false);
            }
            let _ = self.events.send(EngineEvent::Loading { tab: self.key, loading });
        }

        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, http_status_code: c_int) {
            let Some(frame) = frame else { return };
            if frame.is_main() != 0 {
                let url = CefString::from(&frame.url()).to_string();
                let _ = self.events.send(EngineEvent::LoadEnd { tab: self.key, status: http_status_code, url });
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if frame.is_some_and(|f| f.is_main() != 0) {
                let text = error_text.map(|t| t.to_string()).unwrap_or_default();
                let url = failed_url.map(|u| u.to_string()).unwrap_or_default();
                let code = format!("{error_code:?}");
                let _ = self.events.send(EngineEvent::LoadError { tab: self.key, code, text, url });
            }
        }
    }
}

wrap_display_handler! {
    struct GpDisplayHandler {
        page: std::rc::Rc<PageState>,
    }

    // The int-returning callbacks (tooltip, console message, auto resize, cursor) keep their
    // generated 0, which matches CEF's default ("not handled").
    impl DisplayHandler {
        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            *self.page.title.borrow_mut() = title.map(|t| t.to_string()).unwrap_or_default();
        }
    }
}

wrap_life_span_handler! {
    struct GpLifeSpanHandler {
        page: std::rc::Rc<PageState>,
    }

    impl LifeSpanHandler {
        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            self.page.closed.set(true);
        }
    }
}

wrap_request_handler! {
    struct GpRequestHandler {
        net: NetStore,
        key: BrowserKey,
        events: EventSender,
    }

    impl RequestHandler {
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: c_int,
            _is_download: c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut c_int>,
        ) -> Option<ResourceRequestHandler> {
            Some(GpResourceRequestHandler::new(
                self.net.clone(),
                self.key,
                self.events.clone(),
                Arc::new(Mutex::new(None)),
            ))
        }
    }
}

/// The filter of the request being handled, shared with `on_resource_load_complete`.
type CaptureSlot = Arc<Mutex<Option<Arc<Mutex<FilterState>>>>>;

wrap_resource_request_handler! {
    struct GpResourceRequestHandler {
        net: NetStore,
        key: BrowserKey,
        events: EventSender,
        capture: CaptureSlot,
    }

    impl ResourceRequestHandler {
        /// cef-rs installs every callback and its generated default here is RV_CANCEL (zero),
        /// unlike CEF's C++ default: without this override every request is aborted.
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            ReturnValue::CONTINUE
        }

        fn resource_response_filter(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            response: Option<&mut Response>,
        ) -> Option<ResponseFilter> {
            let (request, response) = (request?, response?);
            // HEAD responses have no body. Sites probe endpoints with HEAD before fetching them with GET
            // (sofascore does it for every tab of a match page); storing those only adds empty copies.
            let method = CefString::from(&request.method()).to_string();
            if method.eq_ignore_ascii_case("HEAD") {
                return None;
            }
            let mime = CefString::from(&response.mime_type()).to_string();
            // JSON from any request, plus the page's own HTML document: many sites embed their data in it
            // (server-rendered state) instead of fetching it as JSON.
            let main_document = request.resource_type() == ResourceType::MAIN_FRAME
                && mime.eq_ignore_ascii_case("text/html");
            if !is_json(&mime) && !main_document {
                return None;
            }
            let state = Arc::new(Mutex::new(FilterState {
                url: CefString::from(&request.url()).to_string(),
                method,
                resource_type: resource_type_name(request.resource_type()),
                status: response.status(),
                mime,
                ..Default::default()
            }));
            *self.capture.lock().unwrap() = Some(state.clone());
            Some(CaptureFilter::new(state))
        }

        /// The body is complete only here: the filter cannot tell the end of the stream, because
        /// CEF also calls it with empty input between chunks.
        fn on_resource_load_complete(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _response: Option<&mut Response>,
            status: UrlrequestStatus,
            received_content_length: i64,
        ) {
            let Some(state) = self.capture.lock().unwrap().take() else { return };
            let st = std::mem::take(&mut *state.lock().unwrap());
            if status != UrlrequestStatus::SUCCESS {
                let _ = self.events.send(EngineEvent::CaptureFailed { tab: self.key, url: st.url });
                return;
            }
            let mut net = self.net.lock().unwrap();
            let id = net.len();
            let kind = if is_json(&st.mime) { CaptureKind::Json } else { CaptureKind::Html };
            let _ = self.events.send(EngineEvent::Captured {
                tab: self.key,
                id,
                kind,
                status: st.status,
                bytes: st.body.len(),
                url: st.url.clone(),
            });
            net.push(Captured {
                id,
                tab: self.key,
                kind,
                method: st.method,
                resource_type: st.resource_type,
                received: received_content_length,
                url: st.url,
                status: st.status,
                mime: st.mime,
                body: st.body,
                truncated: st.truncated,
            });
        }
    }
}

fn is_json(mime: &str) -> bool {
    let mime = mime.to_ascii_lowercase();
    mime == "application/json" || mime.ends_with("+json") || mime == "text/json"
}

/// A short name for what made a request.
pub fn resource_type_name(t: ResourceType) -> &'static str {
    match t {
        ResourceType::MAIN_FRAME => "main frame",
        ResourceType::SUB_FRAME => "sub frame",
        ResourceType::XHR => "fetch/xhr",
        ResourceType::SUB_RESOURCE => "sub resource",
        ResourceType::PREFETCH => "prefetch",
        ResourceType::SCRIPT => "script",
        ResourceType::WORKER | ResourceType::SHARED_WORKER => "worker",
        ResourceType::SERVICE_WORKER => "service worker",
        ResourceType::PING => "ping",
        ResourceType::CSP_REPORT => "csp report",
        ResourceType::NAVIGATION_PRELOAD_MAIN_FRAME | ResourceType::NAVIGATION_PRELOAD_SUB_FRAME => "navigation preload",
        _ => "other",
    }
}

#[derive(Default)]
struct FilterState {
    url: String,
    method: String,
    resource_type: &'static str,
    status: i32,
    mime: String,
    /// Bytes read from CEF but not yet written back to it.
    pending: Vec<u8>,
    body: Vec<u8>,
    truncated: bool,
}

wrap_response_filter! {
    struct CaptureFilter {
        state: Arc<Mutex<FilterState>>,
    }

    impl ResponseFilter {
        fn init_filter(&self) -> c_int {
            1
        }

        /// Pass-through: everything read is written back unchanged and copied into `body`.
        /// Per the CEF contract, DONE means "no output pending", NEED_MORE_DATA "output pending".
        fn filter(
            &self,
            data_in: Option<&mut Vec<u8>>,
            data_in_read: Option<&mut usize>,
            data_out: Option<&mut Vec<u8>>,
            data_out_written: Option<&mut usize>,
        ) -> ResponseFilterStatus {
            let mut st = self.state.lock().unwrap();
            let mut read = 0;
            if let Some(input) = data_in {
                st.pending.extend_from_slice(input);
                let room = MAX_BODY.saturating_sub(st.body.len());
                if input.len() > room {
                    st.truncated = true;
                }
                st.body.extend_from_slice(&input[..input.len().min(room)]);
                read = input.len();
            }
            if let Some(r) = data_in_read {
                *r = read;
            }
            let mut written = 0;
            if let Some(out) = data_out {
                written = st.pending.len().min(out.len());
                out[..written].copy_from_slice(&st.pending[..written]);
                st.pending.drain(..written);
            }
            if let Some(w) = data_out_written {
                *w = written;
            }
            if st.pending.is_empty() {
                ResponseFilterStatus::DONE
            } else {
                ResponseFilterStatus::NEED_MORE_DATA
            }
        }
    }
}
