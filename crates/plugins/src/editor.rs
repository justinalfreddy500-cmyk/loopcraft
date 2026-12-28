//! The windows plugin editors show in. On Windows each editor is embedded in a window of ours,
//! owned by the app's window so that it stays in front of it; on macOS it is embedded in the
//! content view of a window of ours. On Linux and FreeBSD a VST3 editor is embedded in an X11
//! window of ours (under XWayland too), kept in front of the app's window when that is an X11
//! one; elsewhere an editor shows in a window of its own when the plugin can make one.
//!
//! shortcut: CLAP editors are embedded on Windows and macOS only: on Linux and FreeBSD embedding
//! wants the host's timer and file extensions, which this host does not offer yet; a CLAP editor
//! that can float still shows.

use std::ffi::{CStr, c_void};

pub const API: &CStr = if cfg!(windows) {
    clap_sys::ext::gui::CLAP_WINDOW_API_WIN32
} else if cfg!(target_os = "macos") {
    clap_sys::ext::gui::CLAP_WINDOW_API_COCOA
} else {
    clap_sys::ext::gui::CLAP_WINDOW_API_X11
};

/// Whether CLAP editors are embedded in windows of ours here.
pub const EMBEDS: bool = cfg!(any(windows, target_os = "macos"));

/// What a file a VST3 editor's run loop watches has for it ([`readable`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// Nothing yet.
    Nothing,
    /// Something to read.
    Data,
    /// The other end closed it, or it is no longer open: its handler is told once, then the file
    /// is no longer watched (it would stay "readable" for ever).
    Ended,
}

impl Ready {
    /// What a polled file has: its end (hung up, failed, or no longer open) before its data.
    pub fn polled(ended: bool, data: bool) -> Ready {
        if ended {
            Ready::Ended
        } else if data {
            Ready::Data
        } else {
            Ready::Nothing
        }
    }
}

/// Whether VST3 editors are embedded in windows of ours here (VST3 bundles do not load on macOS).
pub const WINDOWS: bool = cfg!(any(windows, all(unix, not(target_os = "macos"))));

#[cfg(windows)]
mod win32 {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use std::collections::HashMap;
    use std::sync::{Mutex, PoisonError};
    use std::time::{Duration, Instant};

    use loopcraft_audio::hosted::MenuEntry;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, COLOR_WINDOW, ClientToScreen, CreateFontW, CreatePen, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
        DeleteObject, DrawTextW, EndPaint, FillRect, HBRUSH, InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, Polygon, RoundRect,
        SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW,
        IsWindowVisible, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_CLOSE,
        AppendMenuW, CreatePopupMenu, DestroyMenu, GWLP_HWNDPARENT, GetClientRect, GetParent, GetWindowRect, HMENU, HTCAPTION, HTCLIENT, MF_CHECKED,
        MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu,
        WM_APP, WM_LBUTTONDOWN, WM_NCHITTEST, WM_PAINT, WS_BORDER, WS_CHILD, WS_CLIPCHILDREN, WS_POPUP, WS_VISIBLE,
        WNDCLASSW, WS_EX_TOOLWINDOW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetClassNameW, GetForegroundWindow, HHOOK, MSG,
        PM_REMOVE, PeekMessageW, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_GETMESSAGE, WM_KEYDOWN, WM_NULL, WM_TIMER,
    };

    /// The most time the editors get of one frame of the interface, together.
    const TURN: Duration = Duration::from_millis(8);

    /// The app's own window, which editor windows belong to.
    pub static OWNER: AtomicIsize = AtomicIsize::new(0);

    const CLASS: &[u16] = &[b'L' as u16, b'C' as u16, b'P' as u16, b'l' as u16, b'u' as u16, b'g' as u16, 0];

    const CLIENT: &[u16] = &[b'L' as u16, b'C' as u16, b'P' as u16, b'l' as u16, b'u' as u16, b'g' as u16, b'C' as u16, 0];

    /// Asks a window to show the menu the interface left for it.
    const SHOW_MENU: u32 = WM_APP + 1;

    /// What the interface knows of an editor's window: its title, and the menu to show next.
    #[derive(Default)]
    struct Bar {
        title: String,
        menu: Vec<MenuEntry>,
    }

    static BARS: Mutex<Option<HashMap<isize, Bar>>> = Mutex::new(None);
    /// What was picked in a window's menu; 0 says its arrow was pressed and it wants one.
    static PICKS: Mutex<Vec<(isize, u32)>> = Mutex::new(Vec::new());
    /// Where each plugin's window last stood, so that one reopened comes back there.
    static PLACES: Mutex<Option<HashMap<String, (i32, i32)>>> = Mutex::new(None);
    /// The window made last, for its opener to claim.
    static LAST_OPENED: AtomicIsize = AtomicIsize::new(0);
    static MENU_OPEN: AtomicBool = AtomicBool::new(false);

    fn bars<R>(with: impl FnOnce(&mut HashMap<isize, Bar>) -> R) -> R {
        with(BARS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new))
    }

    fn pick(window: HWND, id: u32) {
        PICKS.lock().unwrap_or_else(PoisonError::into_inner).push((window as isize, id));
        crate::wake();
    }

    /// The height of the strip over the editor, and the width of each of its two buttons.
    fn bar_height(window: HWND) -> i32 {
        // SAFETY: a query on a window, or 0 for none.
        let dpi = if window.is_null() { 0 } else { unsafe { GetDpiForWindow(window) } };
        let scale = if dpi == 0 { scale() } else { f64::from(dpi) / 96.0 };
        (30.0 * scale).round() as i32
    }

    fn rgb(r: u8, g: u8, b: u8) -> u32 {
        u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
    }

    /// The strip: the arrow that opens the menu, the plugin's name, and the cross that closes.
    fn paint(window: HWND) {
        let title = bars(|b| b.get(&(window as isize)).map(|bar| bar.title.clone())).unwrap_or_default();
        let height = bar_height(window);
        // SAFETY: painting our own window between BeginPaint and EndPaint; every object made is deleted.
        unsafe {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(window, &mut ps);
            let mut client: RECT = std::mem::zeroed();
            GetClientRect(window, &mut client);
            let strip = RECT { left: 0, top: 0, right: client.right, bottom: height };
            let back = CreateSolidBrush(rgb(52, 58, 64));
            FillRect(dc, &strip, back);
            let orange = CreatePen(PS_SOLID, 2, rgb(232, 146, 46));
            let fill = CreateSolidBrush(rgb(232, 146, 46));
            let grey = CreatePen(PS_SOLID, 2, rgb(205, 210, 214));
            let old_pen = SelectObject(dc, orange);
            let old_brush = SelectObject(dc, back);
            let pad = height / 8;
            RoundRect(dc, pad + 1, pad, height - pad, height - pad, pad * 2, pad * 2);
            SelectObject(dc, fill);
            let (cx, cy, s) = (height / 2, height / 2, height / 7);
            let triangle = [POINT { x: cx - s, y: cy - s / 2 }, POINT { x: cx + s, y: cy - s / 2 }, POINT { x: cx, y: cy + s }];
            Polygon(dc, triangle.as_ptr(), 3);
            SelectObject(dc, grey);
            let x = client.right - height / 2;
            MoveToEx(dc, x - s, cy - s, std::ptr::null_mut());
            LineTo(dc, x + s + 1, cy + s + 1);
            MoveToEx(dc, x + s, cy - s, std::ptr::null_mut());
            LineTo(dc, x - s - 1, cy + s + 1);
            let face = wide("Segoe UI");
            let font = CreateFontW(-(height * 9 / 20), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, rgb(236, 239, 241));
            let text = wide(&title);
            let mut room = RECT { left: height + pad, top: 0, right: client.right - height, bottom: height };
            DrawTextW(dc, text.as_ptr(), -1, &mut room, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            SelectObject(dc, old_font);
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
            for object in [back, fill, orange, grey, font] {
                DeleteObject(object);
            }
            EndPaint(window, &ps);
        }
    }

    fn popup(entries: &[MenuEntry]) -> HMENU {
        // SAFETY: a menu of our own, filled with strings that outlive each call (Windows copies them).
        unsafe {
            let menu = CreatePopupMenu();
            for entry in entries {
                if entry.label.is_empty() {
                    AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                    continue;
                }
                let label = wide(&entry.label.replace('&', "&&"));
                let mut flags = MF_STRING;
                if entry.checked {
                    flags |= MF_CHECKED;
                }
                if !entry.enabled {
                    flags |= MF_GRAYED;
                }
                if entry.sub.is_empty() {
                    AppendMenuW(menu, flags, entry.id as usize, label.as_ptr());
                } else {
                    AppendMenuW(menu, flags | MF_POPUP, popup(&entry.sub) as usize, label.as_ptr());
                }
            }
            menu
        }
    }

    /// Shows the menu left for `window` under its arrow, and notes what was picked.
    fn show_popup(window: HWND) {
        // Copied out: the menu runs a message loop, in which the interface goes on.
        let entries = bars(|b| b.get(&(window as isize)).map(|bar| bar.menu.clone())).unwrap_or_default();
        if entries.is_empty() {
            return;
        }
        let menu = popup(&entries);
        let mut at = POINT { x: 0, y: bar_height(window) };
        MENU_OPEN.store(true, Ordering::Release);
        // SAFETY: our own window and menu; destroying it takes its submenus with it.
        let chosen = unsafe {
            ClientToScreen(window, &mut at);
            SetForegroundWindow(window);
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, at.x, at.y, 0, window, std::ptr::null());
            DestroyMenu(menu);
            chosen
        };
        MENU_OPEN.store(false, Ordering::Release);
        if chosen > 0 {
            pick(window, chosen as u32);
        }
    }

    /// Gives the editors their turn to draw. Windows hands out timers and repaints only when nothing
    /// else waits in the thread's queue, and an interface that draws without a pause (a song
    /// playing, a meter moving) always leaves something there: an editor drawn by a timer or a
    /// repaint of its own would stay blank. Bounded, so a busy editor cannot hold the interface.
    pub fn serve() {
        let windows: Vec<isize> = bars(|b| b.keys().copied().collect());
        if windows.is_empty() {
            return;
        }
        let started = Instant::now();
        let turn = |of: HWND, message: u32, most: u32| {
            for _ in 0..most {
                if started.elapsed() > TURN {
                    return;
                }
                // SAFETY: this thread's own queue, into a message of ours, handed on as the event loop does.
                unsafe {
                    let mut next: MSG = std::mem::zeroed();
                    if PeekMessageW(&mut next, of, message, message, PM_REMOVE) == 0 {
                        return;
                    }
                    DispatchMessageW(&next);
                }
            }
        };
        // Timers of any window: an editor may keep its own in a hidden one. Repaints only of ours
        // and of what is in them; the app's window is drawn by its own loop.
        turn(std::ptr::null_mut(), WM_TIMER, 32);
        for window in windows {
            turn(window as HWND, WM_PAINT, 8);
        }
    }

    /// The editor windows put away while the app asks something, to bring back after it.
    static AWAY: Mutex<Vec<isize>> = Mutex::new(Vec::new());

    /// Puts the editor windows away, or brings back those it put away. They stand over the app's
    /// window, so a question it asks (whether to save, on closing) would be hidden behind them.
    pub fn put_away(away: bool) {
        let mut kept = AWAY.lock().unwrap_or_else(PoisonError::into_inner);
        if !away && kept.is_empty() {
            return;
        }
        let open: Vec<isize> = bars(|b| b.keys().copied().collect());
        if away {
            for window in open {
                // SAFETY: our own windows, on their thread.
                unsafe {
                    if IsWindowVisible(window as HWND) != 0 {
                        ShowWindow(window as HWND, SW_HIDE);
                        if !kept.contains(&window) {
                            kept.push(window);
                        }
                    }
                }
            }
            return;
        }
        for window in std::mem::take(&mut *kept) {
            if open.contains(&window) {
                // SAFETY: as above; one taken down since is no longer among the open ones.
                unsafe { ShowWindow(window as HWND, SW_SHOWNOACTIVATE) };
            }
        }
    }

    pub fn claim_last() -> Option<isize> {
        Some(LAST_OPENED.swap(0, Ordering::AcqRel)).filter(|w| *w != 0)
    }

    /// Titles the window `window` and sets whether it is Detached: a window of its own, which the
    /// app's no longer keeps under it.
    pub fn set_bar(window: isize, title: &str, detached: bool) {
        let changed = bars(|b| {
            let Some(bar) = b.get_mut(&window) else { return false };
            let changed = bar.title != title;
            if changed {
                bar.title = title.to_string();
            }
            changed
        });
        let hwnd = window as HWND;
        let owner = if detached { 0 } else { OWNER.load(Ordering::Acquire) };
        // SAFETY: our own window.
        unsafe {
            if changed {
                InvalidateRect(hwnd, std::ptr::null(), 1);
            }
            if GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) != owner {
                SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner);
            }
        }
    }

    pub fn show_menu(window: isize, entries: Vec<MenuEntry>) {
        let there = bars(|b| b.get_mut(&window).map(|bar| bar.menu = entries).is_some());
        if there {
            // SAFETY: our own window.
            unsafe { PostMessageW(window as HWND, SHOW_MENU, 0, 0) };
        }
    }

    pub fn take_picks() -> Vec<(isize, u32)> {
        std::mem::take(&mut *PICKS.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The plug-in owns a child HWND and may take its own keyboard messages.
    /// Observe the host UI thread's queue, only for our foreground editor window.
    unsafe extern "system" fn editor_keys(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
        if code >= 0 && w == PM_REMOVE as WPARAM && l != 0 {
            // SAFETY: WH_GETMESSAGE supplies a writable MSG for this call.
            let message = unsafe { &mut *(l as *mut MSG) };
            if message.message == WM_KEYDOWN && message.wParam == WPARAM::from(VK_ESCAPE) && !MENU_OPEN.load(Ordering::Acquire) {
                // SAFETY: these calls inspect the message's HWND and our registered class.
                unsafe {
                    let root = GetAncestor(message.hwnd, GA_ROOT);
                    if !root.is_null() && root == GetForegroundWindow() {
                        let mut name = [0u16; CLASS.len()];
                        let len = GetClassNameW(root, name.as_mut_ptr(), name.len() as i32);
                        if len as usize == CLASS.len() - 1 && name.as_slice() == CLASS {
                            // Only the initial keydown closes an editor. Eat its repeats too,
                            // so holding Escape cannot close another plug-in through this hook.
                            if message.lParam & (1 << 30) == 0 {
                                PostMessageW(root, WM_CLOSE, 0, 0);
                            }
                            message.message = WM_NULL;
                        }
                    }
                }
            }
        }
        // SAFETY: forward the original hook arguments as required by Windows.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
    }

    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message == WM_CLOSE {
            // Hidden now and taken down on the next idle, after the plugin's editor in it.
            // SAFETY: the window's user data is its `closed` flag, alive as long as the window.
            unsafe {
                let closed = GetWindowLongPtrW(window, GWLP_USERDATA) as *const AtomicBool;
                if let Some(closed) = closed.as_ref() {
                    closed.store(true, Ordering::Release);
                }
                ShowWindow(window, SW_HIDE);
            }
            crate::wake();
            return 0;
        }
        if message == WM_PAINT {
            paint(window);
            return 0;
        }
        if message == SHOW_MENU {
            show_popup(window);
            return 0;
        }
        if message == WM_LBUTTONDOWN {
            let (x, y) = ((l & 0xffff) as i16 as i32, ((l >> 16) & 0xffff) as i16 as i32);
            let height = bar_height(window);
            // SAFETY: a query on our own window.
            let right = unsafe {
                let mut client: RECT = std::mem::zeroed();
                GetClientRect(window, &mut client);
                client.right
            };
            if y < height && x < height {
                pick(window, 0);
            } else if y < height && x >= right - height {
                // SAFETY: our own window.
                unsafe { PostMessageW(window, WM_CLOSE, 0, 0) };
            }
            return 0;
        }
        if message == WM_NCHITTEST {
            // SAFETY: the default answer, then where the pointer is within our own window.
            unsafe {
                let hit = DefWindowProcW(window, message, w, l);
                if hit != HTCLIENT as LRESULT {
                    return hit;
                }
                let mut rect: RECT = std::mem::zeroed();
                GetWindowRect(window, &mut rect);
                let (x, y) = ((l & 0xffff) as i16 as i32 - rect.left, ((l >> 16) & 0xffff) as i16 as i32 - rect.top);
                let height = bar_height(window);
                // The strip between its buttons drags the window.
                return if y < height && x > height && x < rect.right - rect.left - height { HTCAPTION as LRESULT } else { hit };
            }
        }
        // SAFETY: what Windows hands every window procedure.
        unsafe { DefWindowProcW(window, message, w, l) }
    }

    pub struct Window {
        hwnd: HWND,
        /// The child of it that the editor is embedded in, under the strip.
        client: HWND,
        title: String,
        key_hook: HHOOK,
        closed: Box<AtomicBool>,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, _resizable: bool) -> Result<Window, String> {
            // No frame of Windows' own: the strip we paint is the title bar. (A drag of the edges was
            // never passed on to the editor, so none is offered.)
            let style = WS_POPUP | WS_BORDER | WS_CLIPCHILDREN;
            let closed = Box::new(AtomicBool::new(false));
            // SAFETY: plain Win32 calls with arguments that outlive them; the classes are registered
            // once (a second registration fails harmlessly).
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: CLASS.as_ptr(),
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                    ..std::mem::zeroed()
                };
                RegisterClassW(&class);
                let inner = WNDCLASSW { lpfnWndProc: Some(DefWindowProcW), lpszClassName: CLIENT.as_ptr(), ..class };
                RegisterClassW(&inner);
                let owner = OWNER.load(Ordering::Acquire) as HWND;
                let (w, h) = outer(owner, style, width, height);
                let mut over: RECT = std::mem::zeroed();
                let (mut x, mut y) = (120, 120);
                if !owner.is_null() && GetWindowRect(owner, &mut over) != 0 {
                    x = over.left + ((over.right - over.left - w) / 2).max(0);
                    y = over.top + ((over.bottom - over.top - h) / 2).max(0);
                }
                let kept = PLACES.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|p| p.get(title).copied());
                if let Some(kept) = kept {
                    (x, y) = kept;
                }
                let name = wide(title);
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    CLASS.as_ptr(),
                    name.as_ptr(),
                    style,
                    x,
                    y,
                    w,
                    h,
                    owner,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    return Err("Windows would not make a window for the editor".into());
                }
                let client = CreateWindowExW(
                    0,
                    CLIENT.as_ptr(),
                    std::ptr::null(),
                    WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
                    0,
                    bar_height(hwnd),
                    width.min(16384) as i32,
                    height.min(16384) as i32,
                    hwnd,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if client.is_null() {
                    DestroyWindow(hwnd);
                    return Err("Windows would not make a window for the editor".into());
                }
                bars(|b| b.insert(hwnd as isize, Bar { title: title.to_string(), menu: Vec::new() }));
                LAST_OPENED.store(hwnd as isize, Ordering::Release);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *closed) as isize);
                let key_hook = SetWindowsHookExW(WH_GETMESSAGE, Some(editor_keys), std::ptr::null_mut(), GetCurrentThreadId());
                Ok(Window { hwnd, client, title: title.to_string(), key_hook, closed })
            }
        }

        pub fn handle(&self) -> *mut c_void {
            self.client
        }

        pub fn show(&self) {
            // SAFETY: our own window.
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNORMAL);
                SetForegroundWindow(self.hwnd);
            }
        }

        pub fn raise(&self) {
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            resize_handle(self.client, width, height);
        }

        pub fn closed(&self) -> bool {
            self.closed.load(Ordering::Acquire)
        }

        /// shortcut: a drag of this window's edges is not passed on to the editor yet.
        pub fn user_size(&self) -> Option<(u32, u32)> {
            None
        }

        pub fn revert(&mut self) {}
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: our own window, taken down once; its user data goes with `closed` after it.
            unsafe {
                if !self.key_hook.is_null() {
                    UnhookWindowsHookEx(self.key_hook);
                }
                let mut rect: RECT = std::mem::zeroed();
                if GetWindowRect(self.hwnd, &mut rect) != 0 {
                    let mut places = PLACES.lock().unwrap_or_else(PoisonError::into_inner);
                    places.get_or_insert_with(HashMap::new).insert(self.title.clone(), (rect.left, rect.top));
                }
                bars(|b| b.remove(&(self.hwnd as isize)));
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    /// The window's size for an editor of `width` × `height` under its strip.
    fn outer(near: HWND, style: u32, width: u32, height: u32) -> (i32, i32) {
        let below = bar_height(near);
        let mut rect = RECT { left: 0, top: 0, right: width.min(16384) as i32, bottom: height.min(16384) as i32 + below };
        // SAFETY: a plain calculation on our own rectangle.
        unsafe { AdjustWindowRectEx(&mut rect, style, 0, WS_EX_TOOLWINDOW) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// Makes the window around `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW};
        // SAFETY: queries and resizes of our own windows: the editor's holder and the one around it.
        unsafe {
            let window = GetParent(handle);
            let style = GetWindowLongW(window, GWL_STYLE) as u32;
            let (w, h) = outer(window, style, width, height);
            SetWindowPos(window, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
            SetWindowPos(handle, std::ptr::null_mut(), 0, bar_height(window), width.min(16384) as i32, height.min(16384) as i32, SWP_NOZORDER);
            InvalidateRect(window, std::ptr::null(), 1);
        }
    }

    /// The scale the app's window is shown at (1 at 96 DPI).
    pub fn scale() -> f64 {
        let owner = OWNER.load(Ordering::Acquire) as HWND;
        // SAFETY: a query on the app's window, or 0 for none.
        let dpi = if owner.is_null() { 0 } else { unsafe { GetDpiForWindow(owner) } };
        if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
    }
}

#[cfg(windows)]
pub use win32::{Window, claim_last, put_away, resize_handle, scale, serve, set_bar, show_menu, take_picks};

/// Names the app's window, which editor windows belong to (a Win32 `HWND`, an X11 window id;
/// nothing elsewhere).
pub fn set_owner(window: *mut c_void) {
    #[cfg(windows)]
    win32::OWNER.store(window as isize, std::sync::atomic::Ordering::Release);
    #[cfg(all(unix, not(target_os = "macos")))]
    x11::OWNER.store(u32::try_from(window as usize).unwrap_or(0), std::sync::atomic::Ordering::Release);
    #[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
    let _ = window;
}

#[cfg(all(unix, not(target_os = "macos")))]
mod x11 {
    //! One connection to the X11 display for every editor window, opened with the first. A thread
    //! of its own reads what the display sends: a window the user closed is hidden at once and
    //! taken down on the next idle, and the interface is woken for it. It also watches what VST3
    //! editors asked their run loop to watch ([`watch`], [`schedule`]) and wakes the interface
    //! only when one of those files has something to read or a timer is due, so that
    //! [`crate::idle`] runs the loop on the main thread, as VST3 asks. An editor that sits still
    //! costs the interface no frames.
    //!
    //! The thread is also the XEmbed embedder: a window an editor makes in ours (or moves into
    //! it) is told it is embedded (`XEMBED_EMBEDDED_NOTIFY`, which VSTGUI waits for before it
    //! shows itself) and mapped while its `_XEMBED_INFO` asks for it, for as long as it stays in
    //! ours. It is told when our window gains and loses the keyboard, is given the focus it asks
    //! for (`XEMBED_REQUEST_FOCUS`), and is then sent the keys our window gets. A window the user
    //! resizes is noted ([`Window::user_size`]) for the main thread to tell the editor.

    use std::error::Error;
    use std::ffi::{c_int, c_void};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateWindowAux, EventMask, KeyPressEvent,
        NotifyDetail, NotifyMode, PropMode, Property, StackMode, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    /// The app's own window, which editor windows are kept in front of (0: none, or not X11).
    pub static OWNER: AtomicU32 = AtomicU32::new(0);

    /// The files VST3 editors' run loops watch (one entry per handler).
    static WATCHED: Mutex<Vec<c_int>> = Mutex::new(Vec::new());

    /// When the next run-loop timer is due, if one is set.
    static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

    /// The interface was woken for the run loop and has not idled since: no second wake for the
    /// same readable file, which stays readable until the main thread's handler reads it.
    static PENDING: AtomicBool = AtomicBool::new(false);

    /// How long the display is read for at most between two looks at the run loop's timers.
    const TICK: Duration = Duration::from_millis(15);

    /// How long a wake may go unanswered before the interface is woken again.
    const UNANSWERED: Duration = Duration::from_millis(100);

    struct Display {
        conn: RustConnection,
        root: u32,
        black: u32,
        protocols: u32,
        delete: u32,
        name: u32,
        utf8: u32,
        xembed: u32,
        xembed_info: u32,
    }

    /// An editor window open: its id, whether its size is fixed, the size the editor in it has,
    /// the size the window has, the size the user resized it to while the editor is yet to be
    /// told, and when the window was last asked to be the editor's size, and how many times. Then
    /// the windows embedded in it, the one of them that has the focus (asked for it last), and
    /// whether the window has the keyboard.
    struct Open {
        id: u32,
        fixed: bool,
        size: (u32, u32),
        actual: (u32, u32),
        resized: Option<(u32, u32)>,
        asked: Option<(Instant, u32)>,
        children: Vec<u32>,
        focused: Option<u32>,
        active: bool,
    }

    impl Open {
        fn new(id: u32, fixed: bool, size: (u32, u32)) -> Open {
            Open { id, fixed, size, actual: size, resized: None, asked: None, children: Vec::new(), focused: None, active: false }
        }
    }

    /// How long a window manager is given to make a window the size it was asked before it is
    /// asked again, and how many times it is asked. KWin, for one, lets a window's own resize
    /// go while the user drags its border, and the window would stay the size the user left it,
    /// with the editor smaller than it.
    const ASK_AGAIN: Duration = Duration::from_millis(250);
    const ASKS: u32 = 8;

    /// The editor windows open, and the ones the user closed.
    struct Windows {
        open: Vec<Open>,
        closed: Vec<u32>,
    }

    impl Windows {
        fn get(&mut self, id: u32) -> Option<&mut Open> {
            self.open.iter_mut().find(|o| o.id == id)
        }

        /// Whether `id` is one of our editor windows.
        fn ours(&self, id: u32) -> bool {
            self.open.iter().any(|o| o.id == id)
        }

        /// The window `id` is now `size`: whether that is news for its editor (the user resized
        /// it to a size the editor does not have). A window manager that refuses a size reports
        /// the one the window already had: no news, and the window stays asked for.
        fn configured(&mut self, id: u32, size: (u32, u32)) -> bool {
            let Some(open) = self.get(id) else { return false };
            let changed = open.actual != size;
            open.actual = size;
            if open.actual == open.size {
                open.resized = None;
                open.asked = None;
                return false;
            }
            if open.fixed || !changed {
                return false;
            }
            open.resized = Some(size);
            open.asked = None;
            true
        }

        /// The editor in the window `id` is now `size`: whether the window is to be asked to be
        /// that size, and if so whether it is a fixed one. One the user can resize is not asked when it has that size
        /// already, nor when the user has resized it again since: the editor is told that first.
        fn sized(&mut self, id: u32, size: (u32, u32), now: Instant) -> Option<bool> {
            let open = self.get(id)?;
            open.size = size;
            if !open.fixed && (open.resized.is_some() || (open.actual == size && open.asked.is_none())) {
                return None;
            }
            open.asked = Some((now, 0));
            Some(open.fixed)
        }

        /// The window `child` is now in ours, `id`: whether ours has the keyboard.
        fn embedded(&mut self, id: u32, child: u32) -> bool {
            let Some(open) = self.get(id) else { return false };
            if !open.children.contains(&child) {
                open.children.push(child);
            }
            open.active
        }

        /// The window `child` is no longer in ours, `id`.
        fn left(&mut self, id: u32, child: u32) {
            let Some(open) = self.get(id) else { return };
            open.children.retain(|c| *c != child);
            open.focused = open.focused.filter(|c| *c != child);
        }

        /// Whether the window `child` is in one of ours.
        fn embeds(&self, child: u32) -> bool {
            self.open.iter().any(|o| o.children.contains(&child))
        }

        /// The window `id` has the keyboard or no longer has: the windows in it to tell, none
        /// when that is no news.
        fn activated(&mut self, id: u32, active: bool) -> Vec<u32> {
            match self.get(id) {
                Some(open) if open.active != active => {
                    open.active = active;
                    open.children.clone()
                }
                _ => Vec::new(),
            }
        }

        /// The windows that are still not the size of their editor, long enough after they were
        /// asked, to be asked again; each with that size.
        fn ask_again(&mut self, now: Instant) -> Vec<(u32, (u32, u32))> {
            let mut again = Vec::new();
            for open in &mut self.open {
                let Some((at, asks)) = open.asked else { continue };
                if open.actual == open.size || asks >= ASKS {
                    open.asked = None;
                } else if now.duration_since(at) >= ASK_AGAIN {
                    open.asked = Some((now, asks + 1));
                    again.push((open.id, open.size));
                }
            }
            again
        }
    }

    /// Whether a focus event of our window says that it, with the windows in it, gained or lost
    /// the keyboard: not one for a grab (a menu, the window manager's keys), not a move between
    /// our window and one in it, and not one that only follows the pointer.
    fn moves_keyboard(mode: NotifyMode, detail: NotifyDetail) -> bool {
        let grab = mode == NotifyMode::GRAB || mode == NotifyMode::UNGRAB;
        !grab && [NotifyDetail::ANCESTOR, NotifyDetail::VIRTUAL, NotifyDetail::NONLINEAR, NotifyDetail::NONLINEAR_VIRTUAL].contains(&detail)
    }

    /// The XEmbed messages' opcodes, the details of `XEMBED_FOCUS_IN` (the focus stays where the
    /// client had it, or goes to its first or last control), and `XEMBED_MAPPED`, the flag in
    /// `_XEMBED_INFO` that asks to be shown.
    const EMBEDDED_NOTIFY: u32 = 0;
    const WINDOW_ACTIVATE: u32 = 1;
    const WINDOW_DEACTIVATE: u32 = 2;
    const REQUEST_FOCUS: u32 = 3;
    const FOCUS_IN: u32 = 4;
    const FOCUS_OUT: u32 = 5;
    const FOCUS_NEXT: u32 = 6;
    const FOCUS_PREV: u32 = 7;
    const FOCUS_CURRENT: u32 = 0;
    const FOCUS_FIRST: u32 = 1;
    const FOCUS_LAST: u32 = 2;
    const XEMBED_MAPPED: u32 = 1;

    static WINDOWS: Mutex<Windows> = Mutex::new(Windows { open: Vec::new(), closed: Vec::new() });
    static DISPLAY: OnceLock<Option<Display>> = OnceLock::new();

    fn windows() -> std::sync::MutexGuard<'static, Windows> {
        WINDOWS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn display() -> Result<&'static Display, String> {
        let display = DISPLAY.get_or_init(|| match connect() {
            Ok(display) => {
                if let Err(e) = std::thread::Builder::new().name("plugin editors".into()).spawn(read) {
                    log::warn!("plugin editor windows are not watched: {e}");
                }
                Some(display)
            }
            Err(e) => {
                log::warn!("plugin editors have no X11 display: {e}");
                None
            }
        });
        display.as_ref().ok_or_else(|| "there is no X11 display to show the editor on (is XWayland running?)".to_string())
    }

    fn connect() -> Result<Display, Box<dyn Error>> {
        // The pure-Rust connection: it is safe to share between the threads that use it.
        let (conn, screen) = RustConnection::connect(None)?;
        let (root, black) = conn.setup().roots.get(screen).map(|s| (s.root, s.black_pixel)).ok_or("the X11 display has no such screen")?;
        let atom = |name: &[u8]| -> Result<u32, Box<dyn Error>> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        let (protocols, delete, name, utf8) = (atom(b"WM_PROTOCOLS")?, atom(b"WM_DELETE_WINDOW")?, atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?);
        let (xembed, xembed_info) = (atom(b"_XEMBED")?, atom(b"_XEMBED_INFO")?);
        Ok(Display { conn, root, black, protocols, delete, name, utf8, xembed, xembed_info })
    }

    /// Sends the embedded window `child` an XEmbed message.
    fn tell(display: &Display, child: u32, time: u32, opcode: u32, detail: u32, data: u32) {
        let message = ClientMessageEvent::new(32, child, display.xembed, [time, opcode, detail, data, 0]);
        let _ = display.conn.send_event(false, child, EventMask::NO_EVENT, message);
    }

    /// The editor made the window `child` in ours, `parent`, or moved it there: it is told it is
    /// embedded, its `_XEMBED_INFO` is watched, and it is shown if that asks for it.
    fn embed(display: &Display, parent: u32, child: u32) {
        let active = windows().embedded(parent, child);
        let _ = display.conn.change_window_attributes(child, &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE));
        tell(display, child, x11rb::CURRENT_TIME, EMBEDDED_NOTIFY, 0, parent);
        if active {
            tell(display, child, x11rb::CURRENT_TIME, WINDOW_ACTIVATE, 0, 0);
        }
        map_as_asked(display, child);
    }

    /// The flags in the embedded window `child`'s `_XEMBED_INFO`, if it has one.
    fn xembed_flags(display: &Display, child: u32) -> Option<u32> {
        let reply = display.conn.get_property(false, child, display.xembed_info, display.xembed_info, 0, 2).ok()?.reply().ok()?;
        reply.value32()?.nth(1)
    }

    /// Shows or hides the embedded window `child` as its `_XEMBED_INFO` asks; a window without
    /// one shows itself, and is left alone.
    fn map_as_asked(display: &Display, child: u32) {
        match xembed_flags(display, child) {
            Some(flags) if flags & XEMBED_MAPPED != 0 => {
                let _ = display.conn.map_window(child);
            }
            Some(_) => {
                let _ = display.conn.unmap_window(child);
            }
            None => {}
        }
    }

    /// An XEmbed message (its time and opcode) from a window embedded in ours, `id`. One that
    /// asks for the focus is given it. One whose Tab went past its last or first control gets
    /// the focus back at the other end: there is nothing else in our window to go to.
    fn asked(display: &Display, id: u32, time: u32, opcode: u32) {
        match opcode {
            REQUEST_FOCUS => {
                // The message does not say who sent it: the last window made that speaks XEmbed.
                let children = windows().get(id).map(|o| o.children.clone()).unwrap_or_default();
                let Some(child) = children.into_iter().rev().find(|c| xembed_flags(display, *c).is_some()) else { return };
                let before = windows().get(id).and_then(|o| o.focused.replace(child));
                if let Some(before) = before.filter(|b| *b != child) {
                    tell(display, before, time, FOCUS_OUT, 0, 0);
                }
                tell(display, child, time, FOCUS_IN, FOCUS_CURRENT, 0);
            }
            FOCUS_NEXT | FOCUS_PREV => {
                if let Some(child) = focused(id) {
                    tell(display, child, time, FOCUS_IN, if opcode == FOCUS_NEXT { FOCUS_FIRST } else { FOCUS_LAST }, 0);
                }
            }
            _ => {}
        }
    }

    /// Our window `id` has the keyboard, or no longer has: the windows in it are told. Whether
    /// there was one to tell.
    fn activate(display: &Display, id: u32, active: bool) -> bool {
        let told = windows().activated(id, active);
        for child in &told {
            tell(display, *child, x11rb::CURRENT_TIME, if active { WINDOW_ACTIVATE } else { WINDOW_DEACTIVATE }, 0, 0);
        }
        !told.is_empty()
    }

    /// The window embedded in ours, `id`, that has the focus.
    fn focused(id: u32) -> Option<u32> {
        windows().get(id).and_then(|o| o.focused)
    }

    /// The thread that reads the display (see the module's docs).
    fn read() {
        let mut woken = Instant::now();
        loop {
            // Waits for a watched file, or a tick; not for a file already reported, while the main
            // thread has yet to read it.
            let pending = waiting(PENDING.load(Ordering::Acquire), woken.elapsed());
            let fds = if pending { Vec::new() } else { WATCHED.lock().unwrap_or_else(PoisonError::into_inner).clone() };
            let readable = wait(&fds, TICK);
            let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { continue };
            let (mut closed, mut resized, mut sent) = (false, false, false);
            loop {
                match display.conn.poll_for_event() {
                    Ok(Some(Event::ClientMessage(event))) if event.type_ == display.protocols && event.data.as_data32()[0] == display.delete => {
                        let _ = display.conn.unmap_window(event.window);
                        windows().closed.push(event.window);
                        closed = true;
                    }
                    Ok(Some(Event::ClientMessage(event))) if event.type_ == display.xembed && event.format == 32 => {
                        let [time, opcode, ..] = event.data.as_data32();
                        asked(display, event.window, time, opcode);
                        sent = true;
                    }
                    Ok(Some(Event::FocusIn(event))) if moves_keyboard(event.mode, event.detail) => {
                        sent |= activate(display, event.event, true);
                    }
                    Ok(Some(Event::FocusOut(event))) if moves_keyboard(event.mode, event.detail) => {
                        sent |= activate(display, event.event, false);
                    }
                    // Our window has the keyboard, not the one in it that has the focus.
                    Ok(Some(Event::KeyPress(event) | Event::KeyRelease(event))) => {
                        if let Some(child) = focused(event.event) {
                            let _ = display.conn.send_event(false, child, EventMask::NO_EVENT, KeyPressEvent { event: child, ..event });
                            sent = true;
                        }
                    }
                    Ok(Some(Event::CreateNotify(event))) if windows().ours(event.parent) => {
                        embed(display, event.parent, event.window);
                        sent = true;
                    }
                    Ok(Some(Event::ReparentNotify(event))) if event.event == event.parent && windows().ours(event.parent) => {
                        embed(display, event.parent, event.window);
                        sent = true;
                    }
                    // Out of ours: what it does with its `_XEMBED_INFO` is no longer our business.
                    Ok(Some(Event::ReparentNotify(event))) if event.event != event.window => {
                        windows().left(event.event, event.window);
                        if !windows().ours(event.parent) {
                            let _ = display.conn.change_window_attributes(event.window, &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT));
                            sent = true;
                        }
                    }
                    Ok(Some(Event::DestroyNotify(event))) => windows().left(event.event, event.window),
                    Ok(Some(Event::ConfigureNotify(event))) if event.event == event.window => {
                        resized |= windows().configured(event.window, (u32::from(event.width), u32::from(event.height)));
                    }
                    Ok(Some(Event::PropertyNotify(event)))
                        if event.atom == display.xembed_info && event.state == Property::NEW_VALUE && windows().embeds(event.window) =>
                    {
                        map_as_asked(display, event.window);
                        sent = true;
                    }
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("the X11 display stopped answering: {e}");
                        return;
                    }
                }
            }
            let again = windows().ask_again(Instant::now());
            for (id, (width, height)) in &again {
                let _ = display.conn.configure_window(*id, &ConfigureWindowAux::new().width(*width).height(*height));
            }
            if closed || sent || !again.is_empty() {
                let _ = display.conn.flush();
            }
            let due = NEXT.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|next| next <= Instant::now());
            let run = !pending && (readable || due);
            if run {
                PENDING.store(true, Ordering::Release);
                woken = Instant::now();
            }
            if closed || resized || run {
                crate::wake();
            }
        }
    }

    /// Whether the interface is still to answer a wake for the run loop, `since` ago: one left
    /// unanswered for too long is woken again.
    fn waiting(pending: bool, since: Duration) -> bool {
        pending && since < UNANSWERED
    }

    /// Waits up to `timeout` for one of `fds` to have something for its handler (something to
    /// read, or its end: a closed file returns at once, and its handler is to be told); whether
    /// one has.
    fn wait(fds: &[c_int], timeout: Duration) -> bool {
        poll(fds, timeout).iter().any(|p| p.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0)
    }

    /// A VST3 editor's run loop watches the file `fd`.
    pub fn watch(fd: c_int) {
        WATCHED.lock().unwrap_or_else(PoisonError::into_inner).push(fd);
    }

    /// A VST3 editor's run loop no longer watches the file `fd` (for one handler).
    pub fn unwatch(fd: c_int) {
        let mut watched = WATCHED.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = watched.iter().position(|&w| w == fd) {
            watched.swap_remove(at);
        }
    }

    /// A VST3 editor set a run-loop timer next due at `at`.
    pub fn schedule(at: Instant) {
        let mut next = NEXT.lock().unwrap_or_else(PoisonError::into_inner);
        *next = Some(next.map_or(at, |n| n.min(at)));
    }

    /// The main thread ran the run loops; their next timer is due at `next`.
    pub fn idled(next: Option<Instant>) {
        *NEXT.lock().unwrap_or_else(PoisonError::into_inner) = next;
        PENDING.store(false, Ordering::Release);
    }

    /// What each of the files `fds` has now.
    pub fn readable(fds: &[c_int]) -> Vec<super::Ready> {
        let polled = poll(fds, Duration::ZERO);
        if polled.is_empty() {
            return vec![super::Ready::Nothing; fds.len()];
        }
        polled.iter().map(|p| super::Ready::polled(p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0, p.revents & libc::POLLIN != 0)).collect()
    }

    /// Polls `fds` for something to read, waiting up to `timeout`: each with what it has, or
    /// nothing when none has anything.
    fn poll(fds: &[c_int], timeout: Duration) -> Vec<libc::pollfd> {
        let mut polled: Vec<libc::pollfd> = fds.iter().map(|&fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
        let ms = c_int::try_from(timeout.as_millis()).unwrap_or(c_int::MAX);
        // SAFETY: poll over an array of our own, its length with it.
        let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, ms) };
        if ready > 0 { polled } else { Vec::new() }
    }

    /// A size fixed at `width` × `height`, as the window manager is told it (`WM_SIZE_HINTS`:
    /// the flags for a minimum and a maximum size, then the fields in order).
    fn fix_size(display: &Display, window: u32, width: u32, height: u32) -> Result<(), Box<dyn Error>> {
        const MIN_AND_MAX: u32 = 16 | 32;
        let hints = [MIN_AND_MAX, 0, 0, 0, 0, width, height, width, height, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        display.conn.change_property32(PropMode::REPLACE, window, AtomEnum::WM_NORMAL_HINTS, AtomEnum::WM_SIZE_HINTS, &hints)?;
        Ok(())
    }

    fn side(n: u32) -> u16 {
        u16::try_from(n.max(1)).unwrap_or(u16::MAX)
    }

    pub struct Window {
        id: u32,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, resizable: bool) -> Result<Window, String> {
            let display = display()?;
            let made = || -> Result<u32, Box<dyn Error>> {
                let conn = &display.conn;
                let id = conn.generate_id()?;
                // Its own size, the windows editors make in it (or move into it), and the keyboard
                // are reported.
                let events =
                    EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY | EventMask::FOCUS_CHANGE | EventMask::KEY_PRESS | EventMask::KEY_RELEASE;
                let aux = CreateWindowAux::new().background_pixel(display.black).event_mask(events);
                conn.create_window(
                    x11rb::COPY_DEPTH_FROM_PARENT,
                    id,
                    display.root,
                    0,
                    0,
                    side(width),
                    side(height),
                    0,
                    WindowClass::INPUT_OUTPUT,
                    x11rb::COPY_FROM_PARENT,
                    &aux,
                )?
                // Made before the editor is handed it: a plugin on a connection of its own makes
                // its window in ours at once.
                .check()?;
                conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
                conn.change_property8(PropMode::REPLACE, id, display.name, display.utf8, title.as_bytes())?;
                conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, b"loopcraft-plugin\0LoopCraft\0")?;
                conn.change_property32(PropMode::REPLACE, id, display.protocols, AtomEnum::ATOM, &[display.delete])?;
                let owner = OWNER.load(Ordering::Acquire);
                if owner != 0 {
                    conn.change_property32(PropMode::REPLACE, id, AtomEnum::WM_TRANSIENT_FOR, AtomEnum::WINDOW, &[owner])?;
                }
                if !resizable {
                    fix_size(display, id, width, height)?;
                }
                conn.flush()?;
                Ok(id)
            };
            let id = made().map_err(|e| format!("X11 would not make a window for the editor: {e}"))?;
            windows().open.push(Open::new(id, !resizable, (u32::from(side(width)), u32::from(side(height)))));
            Ok(Window { id })
        }

        pub fn handle(&self) -> *mut c_void {
            self.id as usize as *mut c_void
        }

        pub fn show(&self) {
            let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { return };
            let _ = display.conn.map_window(self.id);
            let _ = display.conn.configure_window(self.id, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE));
            let _ = display.conn.flush();
        }

        pub fn raise(&self) {
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            resize_handle(self.handle(), width, height);
        }

        pub fn closed(&self) -> bool {
            windows().closed.contains(&self.id)
        }

        /// Puts the window back to the size the editor in it has.
        pub fn revert(&mut self) {
            let size = windows().get(self.id).map(|o| o.size);
            if let Some((width, height)) = size {
                self.resize(width, height);
            }
        }

        /// The size the user resized it to since last asked, for the editor in it.
        pub fn user_size(&self) -> Option<(u32, u32)> {
            windows().get(self.id).and_then(|o| o.resized.take())
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let mut windows = windows();
            windows.open.retain(|o| o.id != self.id);
            windows.closed.retain(|id| *id != self.id);
            drop(windows);
            if let Some(display) = DISPLAY.get().and_then(Option::as_ref) {
                let _ = display.conn.destroy_window(self.id);
                let _ = display.conn.flush();
            }
        }
    }

    /// Makes the window `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        let Some(display) = DISPLAY.get().and_then(Option::as_ref) else { return };
        let Ok(id) = u32::try_from(handle as usize) else { return };
        let size = (u32::from(side(width)), u32::from(side(height)));
        let asked = windows().sized(id, size, Instant::now());
        let Some(fixed) = asked else { return };
        if fixed {
            let _ = fix_size(display, id, width, height);
        }
        let _ = display.conn.configure_window(id, &ConfigureWindowAux::new().width(size.0).height(size.1));
        let _ = display.conn.flush();
    }

    /// The scale editors are shown at: theirs to choose on X11.
    pub fn scale() -> f64 {
        1.0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_file_wakes_only_once_it_has_something_to_read() {
            let mut fds = [0 as c_int; 2];
            // SAFETY: a pipe of our own, closed below.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            let [read, write] = fds;
            assert!(!wait(&[read], Duration::ZERO), "an empty pipe has nothing to read");
            assert!(!wait(&[], Duration::ZERO), "nothing watched, nothing to read");
            // SAFETY: one byte from a live buffer into our pipe.
            assert_eq!(unsafe { libc::write(write, [1u8].as_ptr().cast(), 1) }, 1);
            assert!(wait(&[read], Duration::ZERO));
            assert!(wait(&[read], Duration::from_secs(1)), "a readable file does not wait the timeout");
            assert_eq!(readable(&[read]), vec![super::super::Ready::Data]);
            // SAFETY: our own pipe's writing end, closed once.
            unsafe { libc::close(write) };
            assert_eq!(readable(&[read]), vec![super::super::Ready::Ended], "the other end closed it");
            // SAFETY: our own pipe's reading end, closed once.
            unsafe { libc::close(read) };
        }

        #[test]
        fn a_file_closed_while_watched_ends_rather_than_spinning() {
            // A descriptor that is never open. One closed here could be reused at once by a test
            // running beside this one.
            let closed = c_int::MAX - 8;
            // poll answers at once for a file that is not open: that is its end, for its handler.
            assert!(wait(&[closed], Duration::from_secs(5)));
            assert_eq!(readable(&[closed]), vec![super::super::Ready::Ended]);
        }

        #[test]
        fn a_wake_left_unanswered_is_given_again() {
            assert!(!waiting(false, Duration::ZERO));
            assert!(waiting(true, Duration::ZERO), "no second wake while the first is answered");
            assert!(!waiting(true, UNANSWERED), "but a wake nobody answered is given again");
        }

        #[test]
        fn handlers_watching_the_same_file_let_go_of_it_one_at_a_time() {
            // A descriptor no other test watches.
            let fd = c_int::MAX - 7;
            let count = || WATCHED.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|&&w| w == fd).count();
            watch(fd);
            watch(fd);
            assert_eq!(count(), 2);
            unwatch(fd);
            assert_eq!(count(), 1);
            unwatch(fd);
            unwatch(fd);
            assert_eq!(count(), 0);
        }

        #[test]
        fn only_a_size_the_editor_does_not_have_is_news_for_it() {
            let mut windows = Windows { open: Vec::new(), closed: Vec::new() };
            windows.open.push(Open::new(1, false, (300, 200)));
            windows.open.push(Open::new(2, true, (300, 200)));
            assert!(!windows.configured(1, (300, 200)), "the size it has");
            assert!(windows.configured(1, (400, 250)));
            assert_eq!(windows.get(1).and_then(|o| o.resized.take()), Some((400, 250)));
            assert!(!windows.configured(1, (400, 250)), "told once");
            assert!(!windows.configured(2, (500, 500)), "a fixed size is not resized");
            assert!(!windows.configured(3, (500, 500)), "not one of ours");
            assert!(windows.ours(2) && !windows.ours(3));
        }

        #[test]
        fn a_window_left_bigger_than_its_editor_is_asked_again_until_it_fits() {
            let mut windows = Windows { open: Vec::new(), closed: Vec::new() };
            windows.open.push(Open::new(1, false, (300, 200)));
            let start = Instant::now();
            // The user drags it wider; the editor keeps its shape, and the window is asked to fit.
            assert!(windows.configured(1, (450, 200)));
            assert_eq!(windows.get(1).and_then(|o| o.resized.take()), Some((450, 200)));
            assert_eq!(windows.sized(1, (300, 200), start), Some(false));
            assert!(windows.ask_again(start).is_empty(), "the window manager is given time");
            // It let that go (the drag went on): asked again, and again, a few times at most.
            assert_eq!(windows.ask_again(start + ASK_AGAIN), vec![(1, (300, 200))]);
            assert!(windows.ask_again(start + ASK_AGAIN).is_empty());
            let mut at = start + ASK_AGAIN;
            let mut asks = 1;
            loop {
                at += ASK_AGAIN;
                // A window manager that refuses says so with the size the window already has.
                assert!(!windows.configured(1, (450, 200)), "a refusal is not the user's resize");
                if windows.ask_again(at).is_empty() {
                    break;
                }
                asks += 1;
            }
            assert_eq!(asks, ASKS, "a window manager that never gives in is not asked for ever");
            // Once it fits, it is left alone.
            assert_eq!(windows.sized(1, (300, 200), at), Some(false));
            assert!(!windows.configured(1, (300, 200)), "its own size is no news");
            assert!(windows.ask_again(at + ASK_AGAIN * 4).is_empty());
        }

        #[test]
        fn a_size_the_user_dragged_to_since_is_told_before_the_window_is_asked_anything() {
            let mut windows = Windows { open: vec![Open::new(1, false, (300, 200))], closed: Vec::new() };
            let now = Instant::now();
            assert!(windows.configured(1, (400, 200)));
            assert_eq!(windows.get(1).and_then(|o| o.resized.take()), Some((400, 200)));
            // The drag goes on while the editor takes the first size.
            assert!(windows.configured(1, (500, 200)));
            assert_eq!(windows.sized(1, (400, 200), now), None, "the window is not pulled back under the drag");
            assert_eq!(windows.get(1).and_then(|o| o.resized.take()), Some((500, 200)));
            assert_eq!(windows.sized(1, (500, 200), now), None, "it has that size");
        }

        #[test]
        fn a_window_that_left_is_neither_told_nor_followed() {
            let mut windows = Windows { open: vec![Open::new(1, false, (300, 200))], closed: Vec::new() };
            assert!(!windows.embedded(1, 10));
            assert_eq!(windows.activated(1, true), vec![10]);
            assert!(windows.activated(1, true).is_empty(), "told once");
            assert!(windows.embedded(1, 11), "one embedded later is told the window is active");
            if let Some(open) = windows.get(1) {
                open.focused = Some(10);
            }
            windows.left(1, 10);
            assert!(!windows.embeds(10) && windows.embeds(11));
            assert_eq!(windows.get(1).and_then(|o| o.focused), None);
            assert_eq!(windows.activated(1, false), vec![11]);
        }

        #[test]
        fn the_keyboard_going_to_the_editor_in_a_window_does_not_leave_the_window() {
            assert!(moves_keyboard(NotifyMode::NORMAL, NotifyDetail::NONLINEAR));
            assert!(moves_keyboard(NotifyMode::NORMAL, NotifyDetail::NONLINEAR_VIRTUAL), "from the editor to another window");
            assert!(!moves_keyboard(NotifyMode::NORMAL, NotifyDetail::INFERIOR));
            assert!(!moves_keyboard(NotifyMode::GRAB, NotifyDetail::NONLINEAR));
            assert!(!moves_keyboard(NotifyMode::NORMAL, NotifyDetail::POINTER));
        }

        #[test]
        fn the_earliest_timer_is_the_one_waited_for_until_the_next_idle() {
            let now = Instant::now();
            schedule(now + Duration::from_secs(9));
            schedule(now + Duration::from_secs(3));
            schedule(now + Duration::from_secs(5));
            assert_eq!(*NEXT.lock().unwrap_or_else(PoisonError::into_inner), Some(now + Duration::from_secs(3)));
            PENDING.store(true, Ordering::Release);
            idled(None);
            assert_eq!(*NEXT.lock().unwrap_or_else(PoisonError::into_inner), None);
            assert!(!PENDING.load(Ordering::Acquire));
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub use x11::{Window, idled, readable, resize_handle, scale, schedule, unwatch, watch};

#[cfg(target_os = "macos")]
mod cocoa {
    use std::cell::Cell;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
    use objc2_app_kit::{NSBackingStoreType, NSWindow, NSWindowDelegate, NSWindowStyleMask};
    use objc2_foundation::{NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the delegate adds no `Drop`.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "LoopcraftPluginEditorDelegate"]
        #[ivars = Arc<AtomicBool>]
        struct Delegate;

        unsafe impl NSObjectProtocol for Delegate {}

        unsafe impl NSWindowDelegate for Delegate {
            // The close button hides the window; it is taken down on the next idle, after the
            // plugin's editor in it.
            #[unsafe(method(windowShouldClose:))]
            fn window_should_close(&self, sender: &NSWindow) -> bool {
                self.ivars().store(true, Ordering::Release);
                sender.orderOut(None);
                crate::wake();
                false
            }

            // A drag of its edges: the interface is woken to pass the new size on to the editor
            // (`Window::user_size`), which it would otherwise do only at its next frame.
            #[unsafe(method(windowDidResize:))]
            fn window_did_resize(&self, _notification: &NSNotification) {
                crate::wake();
            }
        }
    );

    impl Delegate {
        fn new(mtm: MainThreadMarker, closed: Arc<AtomicBool>) -> Retained<Delegate> {
            let this = Delegate::alloc(mtm).set_ivars(closed);
            // SAFETY: NSObject's plain initialiser.
            unsafe { msg_send![super(this), init] }
        }
    }

    pub struct Window {
        window: Retained<NSWindow>,
        _delegate: Retained<Delegate>,
        closed: Arc<AtomicBool>,
        /// The size the editor in it was last given, in points.
        size: Cell<(u32, u32)>,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, resizable: bool) -> Result<Window, String> {
            let mtm = MainThreadMarker::new().ok_or("plugin editors are shown from the main thread")?;
            let mut style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
            if resizable {
                style |= NSWindowStyleMask::Resizable;
            }
            let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(f64::from(width.min(16384)), f64::from(height.min(16384))));
            // SAFETY: a plain window of ours, on the main thread; it is not released when closed,
            // so it lives as long as `window` holds it.
            let window = unsafe {
                let window = NSWindow::initWithContentRect_styleMask_backing_defer(NSWindow::alloc(mtm), rect, style, NSBackingStoreType::Buffered, false);
                window.setReleasedWhenClosed(false);
                // In front of the app's window while the app is in front, as the editor's owner.
                window.setLevel(objc2_app_kit::NSFloatingWindowLevel);
                window
            };
            window.setHidesOnDeactivate(true);
            window.setTitle(&NSString::from_str(title));
            window.center();
            let closed = Arc::new(AtomicBool::new(false));
            let delegate = Delegate::new(mtm, closed.clone());
            window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            if window.contentView().is_none() {
                return Err("macOS would not make a window for the editor".into());
            }
            Ok(Window { window, _delegate: delegate, closed, size: Cell::new((width.min(16384), height.min(16384))) })
        }

        /// The window's content view, an `NSView`, that the editor is embedded in.
        pub fn handle(&self) -> *mut c_void {
            self.window.contentView().map_or(std::ptr::null_mut(), |view| Retained::as_ptr(&view).cast_mut().cast())
        }

        pub fn show(&self) {
            self.window.makeKeyAndOrderFront(None);
        }

        pub fn raise(&self) {
            if self.window.isMiniaturized() {
                self.window.deminiaturize(None);
            }
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            resize_window(&self.window, width, height);
            self.size.set((width.clamp(1, 16384), height.clamp(1, 16384)));
        }

        pub fn closed(&self) -> bool {
            self.closed.load(Ordering::Acquire)
        }

        /// Puts the window back to the size the editor was last given.
        pub fn revert(&mut self) {
            let (width, height) = self.size.get();
            resize_window(&self.window, width, height);
        }

        /// The size the user dragged the window to, when it is not the one the editor was given.
        pub fn user_size(&self) -> Option<(u32, u32)> {
            let frame = self.window.contentView()?.frame();
            let now = (frame.size.width.round().clamp(1.0, 16384.0) as u32, frame.size.height.round().clamp(1.0, 16384.0) as u32);
            (now != self.size.get()).then_some(now)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.window.setDelegate(None);
            self.window.close();
        }
    }

    fn resize_window(window: &NSWindow, width: u32, height: u32) {
        window.setContentSize(NSSize::new(f64::from(width.clamp(1, 16384)), f64::from(height.clamp(1, 16384))));
    }

    /// Makes the window whose content view is `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        // SAFETY: `handle` is the content view of one of our windows, alive while its editor is.
        let view = unsafe { handle.cast::<objc2_app_kit::NSView>().as_ref() };
        if let Some(window) = view.and_then(|view| view.window()) {
            resize_window(&window, width, height);
        }
    }

    /// Cocoa sizes are in points, which editors are told in too.
    pub fn scale() -> f64 {
        1.0
    }
}

#[cfg(target_os = "macos")]
pub use cocoa::{Window, resize_handle, scale};

#[cfg(not(any(windows, unix)))]
pub struct Window;

#[cfg(not(any(windows, unix)))]
impl Window {
    pub fn open(_title: &str, _width: u32, _height: u32, _resizable: bool) -> Result<Window, String> {
        Err("plugin editors are shown in windows of their own on this system".into())
    }
    pub fn handle(&self) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn show(&self) {}
    pub fn raise(&self) {}
    pub fn resize(&mut self, _width: u32, _height: u32) {}
    pub fn closed(&self) -> bool {
        true
    }
    pub fn user_size(&self) -> Option<(u32, u32)> {
        None
    }
    pub fn revert(&mut self) {}
}

#[cfg(not(any(windows, unix)))]
pub fn resize_handle(_handle: *mut c_void, _width: u32, _height: u32) {}

#[cfg(not(any(windows, unix)))]
pub fn scale() -> f64 {
    1.0
}

/// Linux's VST3 run loop, where there is none: nothing is ever watched or scheduled.
#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn watch(_fd: std::ffi::c_int) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn unwatch(_fd: std::ffi::c_int) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn schedule(_at: std::time::Instant) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn idled(_next: Option<std::time::Instant>) {}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn readable(fds: &[std::ffi::c_int]) -> Vec<Ready> {
    fds.iter().map(|_| Ready::polled(false, false)).collect()
}
