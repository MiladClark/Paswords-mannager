//! Extension-free login capture for the desktop assistant (Windows).
//!
//! UI Automation tells us which control has focus, whether it is a password
//! field, and the address of the web page that contains it. Browsers never
//! expose the typed password itself (only bullets), so while — and only while —
//! a web password field in a browser has focus, a low-level keyboard hook
//! forwards key presses to this module, which rebuilds what was typed. Keys
//! pressed anywhere else are dropped without being translated or stored.
//! The rebuilt password is checked against the field's length; when it cannot
//! be trusted the assistant asks the person to type it instead.
use super::Capture;
use std::{
    collections::HashMap,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    System::{
        Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
        Variant::{VARIANT, VT_I4},
    },
    UI::Accessibility::{
        CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCondition, IUIAutomationElement,
        IUIAutomationTreeWalker, IUIAutomationValuePattern, TreeScope_Descendants,
        UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
        UIA_EditControlTypeId, UIA_ValuePatternId,
    },
};
use windows::core::Interface;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, GetKeyState, GetKeyboardLayout, ToUnicodeEx, VK_BACK, VK_CAPITAL, VK_CONTROL,
            VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_MENU,
            VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetForegroundWindow, GetMessageW,
            GetWindowThreadProcessId, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PostThreadMessageW,
            SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT,
            WM_SYSKEYDOWN,
        },
    },
};
use zeroize::Zeroizing;

pub type Sink = Arc<dyn Fn(Capture) + Send + Sync>;

#[derive(Clone, Copy)]
struct Key {
    vk: u32,
    scan: u32,
    injected: bool,
    shift: bool,
    ctrl: bool,
    alt: bool,
    caps: bool,
    layout: isize,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
/// The browser window whose keys the hook may forward; 0 when none.
static ARMED: AtomicIsize = AtomicIsize::new(0);
static CAPS: AtomicBool = AtomicBool::new(false);
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static KEYS: OnceLock<SyncSender<Key>> = OnceLock::new();

const BROWSERS: &[&str] = &[
    "chrome.exe", "msedge.exe", "brave.exe", "firefox.exe", "opera.exe", "vivaldi.exe", "arc.exe",
    "chromium.exe", "librewolf.exe", "waterfox.exe", "floorp.exe", "zen.exe", "thorium.exe",
    "whale.exe", "iridium.exe", "palemoon.exe", "seamonkey.exe", "browser.exe", "yandex.exe",
];

fn pressed(key: u16) -> bool {
    // SAFETY: reads global async key state; no pointers involved.
    unsafe { GetAsyncKeyState(key as i32) as u16 & 0x8000 != 0 }
}

unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Never block or allocate here: Windows removes slow low-level hooks.
    if code >= 0 && (wparam == WM_KEYDOWN as usize || wparam == WM_SYSKEYDOWN as usize) && lparam != 0 {
        // SAFETY: for WH_KEYBOARD_LL, lparam points to a valid KBDLLHOOKSTRUCT.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if info.vkCode == VK_CAPITAL as u32 {
            CAPS.fetch_xor(true, Ordering::Relaxed);
        }
        let armed = ARMED.load(Ordering::Relaxed);
        if ENABLED.load(Ordering::Relaxed) && armed != 0 {
            // SAFETY: plain Win32 queries without retained pointers.
            let foreground = unsafe { GetForegroundWindow() } as isize;
            if foreground == armed
                && let Some(keys) = KEYS.get()
            {
                let thread = unsafe { GetWindowThreadProcessId(foreground as HWND, std::ptr::null_mut()) };
                let _ = keys.try_send(Key {
                    vk: info.vkCode,
                    scan: info.scanCode,
                    injected: info.flags & LLKHF_INJECTED != 0,
                    shift: pressed(VK_SHIFT),
                    ctrl: pressed(VK_CONTROL),
                    alt: pressed(VK_MENU),
                    caps: CAPS.load(Ordering::Relaxed),
                    layout: unsafe { GetKeyboardLayout(thread) } as isize,
                });
            }
        }
    }
    // SAFETY: forward every event unchanged; this hook never swallows input.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn start_hook() {
    if HOOK_THREAD.load(Ordering::SeqCst) != 0 {
        return;
    }
    std::thread::spawn(|| unsafe {
        // SAFETY: the hook procedure is a static function; the hook is removed
        // on this same thread before it exits.
        CAPS.store(GetKeyState(VK_CAPITAL as i32) & 1 != 0, Ordering::Relaxed);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), GetModuleHandleW(std::ptr::null()), 0);
        if hook.is_null() {
            return;
        }
        HOOK_THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        UnhookWindowsHookEx(hook);
        HOOK_THREAD.store(0, Ordering::SeqCst);
    });
}

fn stop_hook() {
    let thread = HOOK_THREAD.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: posts a quit message to the hook thread's own queue.
        unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
    }
}

/// Turn capture on or off. Off removes the keyboard hook entirely.
pub fn set_enabled(enabled: bool) {
    ENABLED.store(enabled, Ordering::SeqCst);
    if enabled {
        start_hook();
    } else {
        ARMED.store(0, Ordering::SeqCst);
        stop_hook();
    }
}

pub fn start(sink: Sink) {
    let (sender, receiver) = mpsc::sync_channel(256);
    if KEYS.set(sender).is_err() {
        return;
    }
    std::thread::spawn(move || {
        // SAFETY: initializes COM for this worker thread only.
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return;
        }
        if let Ok(mut worker) = Worker::new(sink) {
            worker.run(receiver);
        }
    });
}

struct Field {
    element: IUIAutomationElement,
    document: IUIAutomationElement,
    origin: String,
    buffer: Zeroizing<String>,
    /// Characters that were already in the field before we saw typing.
    unknown: usize,
    uncertain: bool,
    select_all: bool,
    focused: bool,
    left_at: Option<Instant>,
    submit_at: Option<Instant>,
    mask: Option<usize>,
    plain: Option<Zeroizing<String>>,
    username: String,
}

struct Worker {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    edits: IUIAutomationCondition,
    sink: Sink,
    field: Option<Field>,
    text: Option<(IUIAutomationElement, String)>,
    last_text: Option<(String, Zeroizing<String>, Instant)>,
    checked: Instant,
    browsers: HashMap<u32, bool>,
    own: u32,
}

fn origin_of(url: &str) -> Option<String> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    crate::vault::canonical_origin(url).ok()
}

fn masked(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|first| matches!(first, '•' | '●' | '*' | '∙' | '⚫') && chars.all(|c| c == first))
}

impl Worker {
    fn new(sink: Sink) -> windows::core::Result<Self> {
        // SAFETY: COM is initialized on this thread; all calls are synchronous.
        unsafe {
            let automation: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            if let Ok(timeouts) = automation.cast::<IUIAutomation2>() {
                let _ = timeouts.SetConnectionTimeout(1500);
                let _ = timeouts.SetTransactionTimeout(1500);
            }
            let walker = automation.ControlViewWalker()?;
            let mut value = VARIANT::default();
            (*value.Anonymous.Anonymous).vt = VT_I4;
            (*value.Anonymous.Anonymous).Anonymous.lVal = UIA_EditControlTypeId.0;
            let edits = automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &value)?;
            Ok(Self {
                automation,
                walker,
                edits,
                sink,
                field: None,
                text: None,
                last_text: None,
                checked: Instant::now(),
                browsers: HashMap::new(),
                own: std::process::id(),
            })
        }
    }

    fn run(&mut self, keys: Receiver<Key>) {
        loop {
            match keys.recv_timeout(Duration::from_millis(200)) {
                Ok(key) => self.key(key),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            self.tick();
        }
    }

    fn is_browser(&mut self, pid: u32) -> bool {
        if pid == 0 || pid == self.own {
            return false;
        }
        if self.browsers.len() > 512 {
            self.browsers.clear();
        }
        *self.browsers.entry(pid).or_insert_with(|| {
            // SAFETY: the handle is closed below; the buffer outlives the call.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if process.is_null() {
                    return false;
                }
                let mut buffer = [0u16; 1024];
                let mut length = buffer.len() as u32;
                let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length);
                CloseHandle(process);
                if ok == 0 {
                    return false;
                }
                let path = String::from_utf16_lossy(&buffer[..length as usize]).to_ascii_lowercase();
                let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
                BROWSERS.contains(&name)
            }
        })
    }

    fn reset(&mut self) {
        self.field = None;
        self.text = None;
        self.last_text = None;
    }

    fn tick(&mut self) {
        if !ENABLED.load(Ordering::Relaxed) {
            ARMED.store(0, Ordering::Relaxed);
            self.reset();
            return;
        }
        // SAFETY: plain Win32 queries.
        let foreground = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) } as isize;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(foreground as HWND, &mut pid) };
        let browser = self.is_browser(pid);
        ARMED.store(if browser { foreground } else { 0 }, Ordering::Relaxed);
        if browser && self.checked.elapsed() > Duration::from_millis(250) {
            self.refresh();
        } else if !browser && pid != self.own && let Some(field) = self.field.as_mut().filter(|f| f.focused) {
            // Switched to another app without submitting: keep watching briefly.
            field.focused = false;
            field.left_at = Some(Instant::now());
        }
        self.watch();
    }

    fn compare(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        // SAFETY: both are live COM references.
        unsafe { self.automation.CompareElements(a, b) }.is_ok_and(|same| same.as_bool())
    }

    fn value(element: &IUIAutomationElement) -> Option<Zeroizing<String>> {
        // SAFETY: synchronous UIA calls on a live element.
        unsafe {
            let pattern: IUIAutomationValuePattern = element.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
            Some(Zeroizing::new(pattern.CurrentValue().ok()?.to_string()))
        }
    }

    /// Nearest enclosing web document and its origin.
    fn document(&self, element: &IUIAutomationElement) -> Option<(IUIAutomationElement, String)> {
        let mut current = element.clone();
        for _ in 0..48 {
            // SAFETY: synchronous UIA calls on live elements.
            let parent = unsafe { self.walker.GetParentElement(&current) }.ok()?;
            if unsafe { parent.CurrentControlType() }.ok()? == UIA_DocumentControlTypeId {
                let url = Self::value(&parent)?;
                return Some((parent, origin_of(&url)?));
            }
            current = parent;
        }
        None
    }

    fn refresh(&mut self) {
        self.checked = Instant::now();
        // SAFETY: synchronous UIA calls; failures leave the state unchanged.
        let Ok(element) = (unsafe { self.automation.GetFocusedElement() }) else { return };
        let pid = unsafe { element.CurrentProcessId() }.unwrap_or_default() as u32;
        if pid == self.own {
            // Our own assistant window: never counts as submitting a form.
            return;
        }
        let kind = unsafe { element.CurrentControlType() }.unwrap_or_default();
        let password = kind == UIA_EditControlTypeId && unsafe { element.CurrentIsPassword() }.is_ok_and(|v| v.as_bool());
        if self.field.as_ref().is_some_and(|f| self.compare(&f.element, &element)) {
            if let Some(field) = self.field.as_mut()
                && !field.focused
            {
                field.focused = true;
                field.left_at = None;
                field.submit_at = None;
            }
            return;
        }
        if self.field.as_ref().is_some_and(|f| f.focused) {
            self.leave(kind == UIA_ButtonControlTypeId);
        }
        if let Some((previous, host)) = self.text.take()
            && !self.compare(&previous, &element)
            && let Some(value) = Self::value(&previous)
        {
            let value = Zeroizing::new(value.trim().to_owned());
            if !value.is_empty() && value.len() <= 254 && !value.contains(char::is_whitespace) {
                self.last_text = Some((host, value, Instant::now()));
            }
        }
        if kind != UIA_EditControlTypeId {
            return;
        }
        let Some((document, origin)) = self.document(&element) else { return };
        if !password {
            self.text = Some((element, origin));
            return;
        }
        let existing = Self::value(&element).map(|v| v.chars().count()).unwrap_or(0);
        self.field = Some(Field {
            element,
            document,
            origin,
            buffer: Zeroizing::new(String::new()),
            unknown: existing,
            uncertain: false,
            select_all: false,
            focused: true,
            left_at: None,
            submit_at: None,
            mask: None,
            plain: None,
            username: String::new(),
        });
    }

    /// Focus left the password field: record what it contains now.
    fn leave(&mut self, to_button: bool) {
        let Some(mut field) = self.field.take() else { return };
        field.focused = false;
        self.snapshot(&mut field);
        if to_button {
            field.submit_at = Some(Instant::now() + Duration::from_millis(700));
        } else {
            field.left_at = Some(Instant::now());
        }
        self.field = Some(field);
    }

    fn snapshot(&self, field: &mut Field) {
        if let Some(value) = Self::value(&field.element) {
            if masked(&value) {
                field.mask = Some(value.chars().count());
            } else if !value.is_empty() {
                // Some browsers expose a revealed password as plain text.
                field.plain = Some(value);
            }
        }
        if let Some(username) = self.username(field) {
            field.username = username;
        }
    }

    fn username(&self, field: &Field) -> Option<String> {
        // SAFETY: synchronous UIA calls on live elements.
        unsafe {
            let edits = field.document.FindAll(TreeScope_Descendants, &self.edits).ok()?;
            let mut candidate = None;
            for index in 0..edits.Length().ok()?.min(400) {
                let Ok(edit) = edits.GetElement(index) else { continue };
                if self.compare(&edit, &field.element) {
                    return candidate;
                }
                if edit.CurrentIsPassword().is_ok_and(|v| v.as_bool()) || edit.CurrentIsOffscreen().is_ok_and(|v| v.as_bool()) {
                    continue;
                }
                if let Some(value) = Self::value(&edit) {
                    let value = value.trim();
                    if !value.is_empty() && value.len() <= 254 {
                        candidate = Some(value.to_owned());
                    }
                }
            }
            None
        }
    }

    fn gone(&self, field: &Field) -> bool {
        // SAFETY: synchronous UIA calls; an error means the element is gone.
        unsafe {
            let offscreen = field.element.CurrentIsOffscreen();
            let rect = field.element.CurrentBoundingRectangle();
            let url = Self::value(&field.document).and_then(|url| origin_of(&url));
            offscreen.is_err()
                || offscreen.is_ok_and(|v| v.as_bool())
                || rect.is_ok_and(|r| r.right <= r.left || r.bottom <= r.top)
                || url.is_none_or(|origin| origin != field.origin)
        }
    }

    fn watch(&mut self) {
        let Some(field) = self.field.as_ref() else { return };
        let now = Instant::now();
        let due = field.submit_at.is_some_and(|at| now >= at)
            || (field.left_at.is_some() && !field.focused && self.gone(field));
        if due {
            if let Some(field) = self.field.take() {
                self.finish(field);
            }
        } else if field.left_at.is_some_and(|at| now.duration_since(at) > Duration::from_secs(30)) {
            self.field = None;
        }
    }

    fn finish(&mut self, mut field: Field) {
        if field.focused || field.mask.is_none() {
            self.snapshot(&mut field);
        }
        let typed = field.buffer.chars().count();
        let (password, verified) = if let Some(plain) = field.plain.take() {
            (plain, true)
        } else if typed == 0 {
            return;
        } else {
            let length_ok = field.mask.is_none_or(|mask| mask == 0 || mask == typed);
            let trusted = !field.uncertain && field.unknown == 0 && length_ok;
            (field.buffer.clone(), trusted)
        };
        let mut username = field.username.clone();
        if username.is_empty()
            && let Some((last_host, value, at)) = &self.last_text
            && *last_host == field.origin
            && at.elapsed() < Duration::from_secs(300)
        {
            username = value.to_string();
        }
        (self.sink)(Capture { origin: field.origin.clone(), username, password, verified });
    }

    fn key(&mut self, key: Key) {
        if self.checked.elapsed() > Duration::from_millis(40) && ARMED.load(Ordering::Relaxed) != 0 {
            self.refresh();
        }
        let Some(field) = self.field.as_mut().filter(|f| f.focused) else { return };
        let vk = key.vk as u16;
        if key.injected {
            field.uncertain = true;
        }
        if key.ctrl && !key.alt {
            match key.vk as u8 {
                b'A' => field.select_all = true,
                b'V' => {
                    let pasted = arboard::Clipboard::new().ok().and_then(|mut c| c.get_text().ok()).map(Zeroizing::new);
                    match pasted {
                        Some(text) if !text.contains(['\r', '\n']) => {
                            if field.select_all {
                                field.buffer.clear();
                                field.unknown = 0;
                                field.select_all = false;
                            }
                            field.buffer.push_str(&text);
                        }
                        _ => field.uncertain = true,
                    }
                }
                b'C' => {}
                _ if vk == VK_SHIFT || vk == VK_CONTROL || vk == VK_LCONTROL || vk == VK_MENU => {}
                _ => field.uncertain = true,
            }
            return;
        }
        match vk {
            VK_RETURN => {
                if let Some(mut field) = self.field.take() {
                    self.snapshot(&mut field);
                    field.submit_at = Some(Instant::now() + Duration::from_millis(600));
                    self.field = Some(field);
                }
            }
            VK_BACK => {
                if field.select_all {
                    field.buffer.clear();
                    field.unknown = 0;
                    field.select_all = false;
                } else if field.buffer.pop().is_none() {
                    field.unknown = field.unknown.saturating_sub(1);
                }
            }
            VK_DELETE => {
                if field.select_all {
                    field.buffer.clear();
                    field.unknown = 0;
                    field.select_all = false;
                } else {
                    field.uncertain = true;
                }
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_INSERT => {
                // The caret may have moved; later input could land anywhere.
                field.uncertain |= !(field.buffer.is_empty() && field.unknown == 0) || vk == VK_INSERT;
                field.select_all = false;
            }
            _ => match translate(&key) {
                Typed::Dead => field.uncertain = true,
                Typed::Text(text) => {
                    if field.select_all {
                        field.buffer.clear();
                        field.unknown = 0;
                        field.select_all = false;
                    }
                    field.buffer.push_str(&text);
                }
                Typed::Nothing => {}
            },
        }
    }
}

enum Typed {
    Text(Zeroizing<String>),
    /// A dead key (accent) that combines with the next key: not trusted.
    Dead,
    Nothing,
}

/// The characters a key press produces in the browser's keyboard layout.
fn translate(key: &Key) -> Typed {
    let mut state = [0u8; 256];
    if key.shift {
        state[VK_SHIFT as usize] = 0x80;
        state[VK_LSHIFT as usize] = 0x80;
    }
    if key.ctrl {
        state[VK_CONTROL as usize] = 0x80;
        state[VK_LCONTROL as usize] = 0x80;
    }
    if key.alt {
        state[VK_MENU as usize] = 0x80;
        state[VK_LMENU as usize] = 0x80;
    }
    if key.caps {
        state[VK_CAPITAL as usize] = 0x01;
    }
    let mut output = Zeroizing::new([0u16; 8]);
    // SAFETY: buffers are valid for the call; flag 4 leaves the keyboard
    // state (and pending dead keys) of the browser untouched.
    let count = unsafe { ToUnicodeEx(key.vk, key.scan, state.as_ptr(), output.as_mut_ptr(), 8, 4, key.layout as _) };
    if count < 0 {
        return Typed::Dead;
    }
    let text = Zeroizing::new(String::from_utf16_lossy(&output[..count.max(0) as usize]));
    if text.is_empty() || text.chars().any(char::is_control) {
        Typed::Nothing
    } else {
        Typed::Text(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Opens an isolated, off-screen Microsoft Edge window on a local fixture
    /// page and checks what UI Automation exposes. Nothing is typed and no
    /// real browser profile is used. Run explicitly:
    /// cargo test --lib --no-default-features live_edge -- --ignored
    #[test]
    #[ignore = "Launches a temporary Microsoft Edge window"]
    fn live_edge_exposes_login_fields_to_the_assistant() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let page = "<!doctype html><title>Fixture login</title><form><input type=search value=find aria-label=Search><label>Email <input name=u value=fictional.user@example.test></label><label>Password <input type=password name=p value=Fict1onal!></label><button>Sign in</button></form>";
            for stream in listener.incoming().flatten().take(8) {
                let mut stream = stream;
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len());
            }
        });
        let profile = tempfile::tempdir().unwrap();
        let edge = [
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        ]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .expect("Microsoft Edge");
        let mut child = std::process::Command::new(edge)
            .arg(format!("--user-data-dir={}", profile.path().display()))
            .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--window-position=40,40", "--window-size=800,600", "--new-window"])
            .arg(format!("http://127.0.0.1:{port}/login"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let worker = Worker::new(Arc::new(|_| {})).unwrap();
        let mut result = None;
        for _ in 0..60 {
            std::thread::sleep(Duration::from_millis(500));
            unsafe {
                // Edge may hand the window to another process: find it by title.
                let root = worker.automation.GetRootElement().unwrap();
                let Ok(windows) = root.FindAll(windows::Win32::UI::Accessibility::TreeScope_Children, &worker.automation.CreateTrueCondition().unwrap()) else { continue };
                let mut window = None;
                for index in 0..windows.Length().unwrap_or(0) {
                    let candidate = windows.GetElement(index).unwrap();
                    if candidate.CurrentName().is_ok_and(|name| name.to_string().starts_with("Fixture login")) {
                        window = Some(candidate);
                    }
                }
                let Some(window) = window else { continue };
                let Ok(edits) = window.FindAll(TreeScope_Descendants, &worker.edits) else { continue };
                for index in 0..edits.Length().unwrap_or(0) {
                    let edit = edits.GetElement(index).unwrap();
                    if edit.CurrentIsPassword().is_ok_and(|v| v.as_bool()) {
                        result = Some(edit);
                    }
                }
            }
            if result.is_some() {
                break;
            }
        }
        let password = result.expect("Edge exposed a password field");
        let (document, origin) = worker.document(&password).expect("enclosing web document with an http origin");
        let mask = Worker::value(&password).map(|v| v.to_string()).unwrap_or_default();
        let field = Field {
            element: password,
            document,
            origin: origin.clone(),
            buffer: Zeroizing::new(String::new()),
            unknown: 0,
            uncertain: false,
            select_all: false,
            focused: false,
            left_at: None,
            submit_at: None,
            mask: None,
            plain: None,
            username: String::new(),
        };
        let username = worker.username(&field);
        let _ = child.kill();
        let _ = child.wait();
        // Close the browser processes that use the temporary profile.
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/FI", "IMAGENAME eq msedge.exe", "/FI"])
            .arg("WINDOWTITLE eq Fixture login*")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        println!("origin={origin} mask={:?} username={username:?}", mask.chars().count());
        assert_eq!(origin, format!("http://127.0.0.1:{port}"));
        assert!(masked(&mask) && mask.chars().count() == "Fict1onal!".len(), "password value must be masked bullets of the same length");
        assert_eq!(username.as_deref(), Some("fictional.user@example.test"));
    }

    #[test]
    fn key_presses_translate_in_the_browser_layout() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KLF_NOTELLSHELL, LoadKeyboardLayoutW, MapVirtualKeyW, MAPVK_VK_TO_VSC};
        let load = |id: &str| {
            let id: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
            // SAFETY: loads a system layout into this test process only.
            unsafe { LoadKeyboardLayoutW(id.as_ptr(), KLF_NOTELLSHELL) as isize }
        };
        let us = load("00000409");
        let persian = load("00000429");
        let key = |vk: u8, shift: bool, caps: bool, layout: isize| Key {
            vk: vk as u32,
            // SAFETY: pure lookup.
            scan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) },
            injected: false,
            shift,
            ctrl: false,
            alt: false,
            caps,
            layout,
        };
        let text = |k: Key| match translate(&k) {
            Typed::Text(t) => t.to_string(),
            Typed::Dead => "<dead>".into(),
            Typed::Nothing => String::new(),
        };
        assert_eq!(text(key(b'A', false, false, us)), "a");
        assert_eq!(text(key(b'A', true, false, us)), "A");
        assert_eq!(text(key(b'A', false, true, us)), "A");
        assert_eq!(text(key(b'1', true, false, us)), "!");
        assert_eq!(text(key(b'2', false, false, us)), "2");
        assert_eq!(text(key(0x0D, false, false, us)), "");
        assert_eq!(text(key(0x08, false, false, us)), "");
        if persian != 0 {
            assert_eq!(text(key(b'A', false, false, persian)), "ش");
        }
    }

    #[test]
    fn mask_detection_accepts_only_repeated_bullets() {
        assert!(super::masked("••••"));
        assert!(super::masked("●●"));
        assert!(!super::masked("•a••"));
        assert!(!super::masked(""));
        assert!(!super::masked("secret"));
        assert_eq!(super::origin_of("https://example.test/login?x=1").as_deref(), Some("https://example.test"));
        assert!(super::origin_of("chrome://settings").is_none());
        assert!(super::origin_of("example.test").is_none());
    }
}
