//! FeatherFPS: a tiny FPS and hardware overlay.
//!
//! One thread runs the window, tray icon and timer; a second one sits inside
//! ETW's `ProcessTrace` and records presents of the foreground program.

#![windows_subsystem = "windows"]

mod canvas;
mod config;
mod etw;
mod sensors;
mod stats;

use canvas::{Canvas, Font, GREEN, ORANGE, WHITE};
use config::{Config, Corner};
use sensors::{Gpu, Sensors};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const APP: &str = "FeatherFPS";
const WM_TRAY: u32 = WM_APP + 1;
const TIMER: usize = 1;
const IDLE_MS: u32 = 500;
const SENSOR_INTERVAL: Duration = Duration::from_secs(1);
const SENSOR_LINGER: Duration = Duration::from_secs(10);

const ID_SHOW: usize = 1;
const ID_COMPACT: usize = 2;
const ID_EDIT: usize = 3;
const ID_RELOAD: usize = 4;
const ID_EXIT: usize = 5;
const ID_CORNER: usize = 10;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

struct Row {
    label: &'static str,
    color: u32,
    value: String,
}

struct App {
    window: HWND,
    taskbar_created: u32,
    icon: HICON,
    config: Config,
    session: Option<etw::Session>,
    enabled: bool,
    visible: bool,
    interval: u32,
    /// Foreground process and whether it may get an overlay.
    foreground: (u32, bool),
    fullscreen: FullscreenNotice,
    sensors: Option<Sensors>,
    sensors_read: Option<Instant>,
    last_game: Instant,
    cpu: u32,
    ram: u64,
    gpu: Gpu,
    font: Option<Font>,
    canvas: Option<Canvas>,
    graph: Vec<f32>,
}

/// Windows draws nothing over a game in exclusive fullscreen, notifications
/// included, so the explanation is held back until the game is left.
#[derive(Default)]
struct FullscreenNotice {
    /// Programs already explained, so each is mentioned once per run.
    seen: Vec<String>,
    pending: Option<String>,
}

thread_local! {
    static STATE: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn main() {
    unsafe {
        // A relaunched, elevated copy waits briefly for the first one to leave.
        let name = wide("FeatherFPS-single-instance");
        let mutex = CreateMutexW(null(), 0, name.as_ptr());
        let wait = WaitForSingleObject(mutex, 3000);
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            // Also reached when the running copy is elevated and we are not:
            // its mutex cannot be opened, so the wait fails at once.
            message(
                "FeatherFPS is already running. Look for the green \"60\" icon in the tray, \
                 next to the clock.\n\nThe overlay appears when a game is in front. Press \
                 Ctrl+Shift+F10 if it was switched off.",
                MB_ICONINFORMATION,
            );
            return;
        }

        let session = match etw::Session::start() {
            Ok(s) => s,
            Err(ERROR_ACCESS_DENIED) if IsUserAnAdmin() == 0 => {
                ReleaseMutex(mutex);
                CloseHandle(mutex);
                relaunch_elevated();
                return;
            }
            Err(code) => {
                let text = format!("Windows refused to start frame tracing (error {code}).");
                message(&text, MB_ICONERROR);
                return;
            }
        };

        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if !run(session) {
            message("Could not create the overlay window.", MB_ICONERROR);
        }
    }
}

fn message(text: &str, icon: MESSAGEBOX_STYLE) {
    let (text, title) = (wide(text), wide(APP));
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), icon) };
}

/// Frame tracing needs administrator rights (or membership of the
/// "Performance Log Users" group), so ask for them through UAC.
fn relaunch_elevated() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let (verb, exe) = (wide("runas"), wide(&exe.to_string_lossy()));
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            exe.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
}

unsafe fn run(session: etw::Session) -> bool {
    unsafe {
        let class = wide(APP);
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);
        let window = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return false;
        }

        let app = App {
            window,
            taskbar_created: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            icon: make_icon(),
            config: Config::load(),
            session: Some(session),
            enabled: true,
            visible: false,
            interval: IDLE_MS,
            foreground: (0, false),
            fullscreen: FullscreenNotice::default(),
            sensors: None,
            sensors_read: None,
            last_game: Instant::now(),
            cpu: 0,
            ram: 0,
            gpu: Gpu::default(),
            font: None,
            canvas: None,
            graph: Vec::new(),
        };
        app.tray(NIM_ADD);
        // Let Explorer (not elevated) tell us when the taskbar restarts.
        ChangeWindowMessageFilterEx(window, app.taskbar_created, MSGFLT_ALLOW, null_mut());
        STATE.with(|s| *s.borrow_mut() = Some(app));

        let mods = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
        RegisterHotKey(window, ID_SHOW as i32, mods, VK_F10 as u32);
        RegisterHotKey(window, ID_COMPACT as i32, mods, VK_F11 as u32);
        SetTimer(window, TIMER, IDLE_MS, None);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }
        true
    }
}

/// Run `f` on the app, unless it is already borrowed further up the stack
/// (Windows can re-enter the window procedure from inside an API call).
fn with_app(f: impl FnOnce(&mut App)) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut()
            && let Some(app) = s.as_mut()
        {
            f(app);
        }
    });
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER => with_app(App::tick),
        WM_HOTKEY => command(window, w),
        WM_TRAY if l as u32 == WM_RBUTTONUP || l as u32 == WM_LBUTTONUP => {
            let mut view = None;
            with_app(|a| view = Some((a.enabled, a.config.compact, a.config.corner)));
            // The menu runs its own message loop, so the app must not be
            // borrowed while it is open.
            if let Some((enabled, compact, corner)) = view {
                let id = unsafe { tray_menu(window, enabled, compact, corner) };
                command(window, id);
            }
        }
        // ENDSESSION: stop the trace session before Windows kills us.
        WM_DESTROY | WM_ENDSESSION if msg == WM_DESTROY || w != 0 => {
            with_app(|a| {
                a.session = None;
                a.sensors = None;
                a.tray(NIM_DELETE);
            });
            unsafe { PostQuitMessage(0) };
        }
        _ => {
            with_app(|a| {
                if msg == a.taskbar_created {
                    a.tray(NIM_ADD);
                }
            });
            return unsafe { DefWindowProcW(window, msg, w, l) };
        }
    }
    0
}

fn command(window: HWND, id: usize) {
    match id {
        ID_SHOW => with_app(|a| {
            a.enabled = !a.enabled;
            a.tick();
        }),
        ID_COMPACT => with_app(|a| {
            a.config.compact = !a.config.compact;
            a.config.save();
            a.tick();
        }),
        ID_EDIT => {
            let path = Config::path();
            if !path.exists() {
                with_app(|a| a.config.save());
            }
            // Full path: this process is elevated, so do not search for it.
            let windows = std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into());
            let exe = wide(&format!(r"{windows}\notepad.exe"));
            let arg = wide(&format!("\"{}\"", path.display()));
            unsafe {
                ShellExecuteW(
                    null_mut(),
                    null(),
                    exe.as_ptr(),
                    arg.as_ptr(),
                    null(),
                    SW_SHOWNORMAL,
                );
            }
        }
        ID_RELOAD => with_app(|a| {
            a.config = Config::load();
            a.foreground = (0, false);
            a.font = None;
            a.sensors = None; // the GPU row may have been switched
            a.sensors_read = None;
            a.tick();
        }),
        ID_EXIT => unsafe {
            DestroyWindow(window);
        },
        _ => {
            if let Some(c) = id.checked_sub(ID_CORNER).and_then(|i| Corner::ALL.get(i)) {
                with_app(|a| {
                    a.config.corner = c.0;
                    a.config.save();
                    a.tick();
                });
            }
        }
    }
}

unsafe fn tray_menu(window: HWND, enabled: bool, compact: bool, corner: Corner) -> usize {
    unsafe {
        let menu = CreatePopupMenu();
        let add = |id: usize, checked: bool, text: &str| {
            let flags = MF_STRING | if checked { MF_CHECKED } else { 0 };
            AppendMenuW(menu, flags, id, wide(text).as_ptr());
        };
        let separator = || AppendMenuW(menu, MF_SEPARATOR, 0, null());
        add(ID_SHOW, enabled, "Show overlay\tCtrl+Shift+F10");
        add(ID_COMPACT, compact, "FPS only\tCtrl+Shift+F11");
        separator();
        for (i, (c, name)) in Corner::ALL.iter().enumerate() {
            add(ID_CORNER + i, *c == corner, name);
        }
        separator();
        add(ID_EDIT, false, "Edit settings");
        add(ID_RELOAD, false, "Reload settings");
        separator();
        add(ID_EXIT, false, "Exit");

        let mut p: POINT = zeroed();
        GetCursorPos(&mut p);
        // Without this the menu would not close when clicking elsewhere.
        SetForegroundWindow(window);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let id = TrackPopupMenu(menu, flags, p.x, p.y, 0, window, null());
        DestroyMenu(menu);
        id as usize
    }
}

fn make_icon() -> HICON {
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    let Some(mut c) = Canvas::new(size, size) else {
        return null_mut();
    };
    let font = Font::new(size * 9 / 10);
    c.clear();
    let x = (size - 2 * font.char_w) / 2;
    c.text(&font, x, (size - font.line_h) / 2, GREEN, "60");
    c.into_icon()
}

impl App {
    fn tray(&self, action: NOTIFY_ICON_MESSAGE) {
        let mut d: NOTIFYICONDATAW = unsafe { zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.window;
        d.uID = 1;
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        d.uCallbackMessage = WM_TRAY;
        d.hIcon = self.icon;
        copy_text(&mut d.szTip, APP);
        unsafe { Shell_NotifyIconW(action, &d) };
    }

    fn tick(&mut self) {
        let shown = self.enabled && self.update();
        self.check_fullscreen(shown);
        if shown != self.visible {
            self.visible = shown;
            unsafe { ShowWindow(self.window, if shown { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
        }
        if !self.enabled {
            etw::set_target(0);
        }
        if !shown && self.sensors.is_some() && self.last_game.elapsed() > SENSOR_LINGER {
            self.sensors = None;
            self.sensors_read = None;
        }
        let interval = if shown {
            self.config.refresh_ms
        } else {
            IDLE_MS
        };
        if interval != self.interval {
            self.interval = interval;
            unsafe { SetTimer(self.window, TIMER, interval, None) };
        }
    }

    fn check_fullscreen(&mut self, shown: bool) {
        if shown {
            let name = process_name_cached(self.foreground.0);
            if !self.fullscreen.seen.contains(&name) && exclusive_fullscreen() {
                self.fullscreen.seen.push(name.clone());
                self.fullscreen.pending = Some(name);
            }
        } else if self.fullscreen.pending.is_some()
            && !exclusive_fullscreen()
            && let Some(name) = self.fullscreen.pending.take()
        {
            self.notify(
                "Overlay hidden by fullscreen?",
                &format!(
                    "{name} is in exclusive fullscreen, which can hide the overlay. \
                     Switch the game to borderless or windowed mode to see it."
                ),
            );
        }
    }

    fn notify(&self, title: &str, text: &str) {
        let mut d: NOTIFYICONDATAW = unsafe { zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.window;
        d.uID = 1;
        d.uFlags = NIF_INFO;
        d.dwInfoFlags = NIIF_INFO;
        copy_text(&mut d.szInfoTitle, title);
        copy_text(&mut d.szInfo, text);
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    /// Redraw for the foreground program; false if it has nothing to show.
    fn update(&mut self) -> bool {
        let game = unsafe { GetForegroundWindow() };
        let pid = window_process(game);
        if pid != self.foreground.0 {
            let allowed = pid != 0
                && pid != std::process::id()
                && !self.config.exclude.contains(&process_name(pid));
            self.foreground = (pid, allowed);
        }
        let target = if self.foreground.1 { pid } else { 0 };
        etw::set_target(target);
        if target == 0 {
            return false;
        }
        if let Some(s) = &self.session {
            s.flush();
        }

        // Scale with the display the game is on.
        let dpi = unsafe { GetDpiForWindow(game) }.max(96) as i32;
        let size = self.config.font_size * dpi / 96;
        if self.font.as_ref().is_some_and(|f| f.size != size) {
            self.font = None;
        }
        let font = self.font.get_or_insert_with(|| Font::new(size));
        let (char_w, line_h) = (font.char_w, font.line_h);

        const LABEL: i32 = 6;
        let pad = line_h / 3;
        let chars = LABEL + if self.config.compact { 8 } else { 24 };
        let inner = chars * char_w;

        let summary = etw::tracker().summary(now(), &mut self.graph, inner as usize);
        let Some(s) = summary else { return false };
        self.last_game = Instant::now();

        let mut rows = Vec::with_capacity(6);
        let mut row = |label, color, value| {
            rows.push(Row {
                label,
                color,
                value,
            })
        };
        if self.config.compact {
            row("FPS", GREEN, format!("{:>4.0}", s.fps));
        } else {
            self.read_sensors();
            let c = &self.config;
            let g = &self.gpu;
            if c.gpu && g.load.is_some() {
                let mut v = format!("{:>4} %", g.load.unwrap_or(0));
                if let Some(t) = g.temp {
                    v += &format!("{t:>4} °C");
                }
                if let Some(w) = g.watts {
                    v += &format!("{w:>6} W");
                }
                row("GPU", ORANGE, v);
                if let Some(m) = g.vram_mb {
                    let clock = g.clock.map_or(String::new(), |c| format!("{c:>7} MHz"));
                    row("VRAM", ORANGE, format!("{m:>5} MB{clock}"));
                }
            }
            if c.cpu {
                row("CPU", ORANGE, format!("{:>4} %", self.cpu));
            }
            if c.ram {
                row("RAM", ORANGE, format!("{:>5} MB", self.ram));
            }
            row(
                "FPS",
                GREEN,
                format!("{:>4.0}{:>9.1} ms", s.fps, s.frame_ms),
            );
            if c.lows {
                row(
                    "AVG",
                    GREEN,
                    format!("{:>4.0}   1% LOW{:>5.0}", s.avg, s.low1),
                );
            }
        }

        let graph_h = if self.config.graph && !self.config.compact {
            line_h * 2
        } else {
            0
        };
        let w = inner + 2 * pad;
        let graph_y = pad + rows.len() as i32 * line_h + pad / 2;
        let h = if graph_h > 0 {
            graph_y + graph_h + pad
        } else {
            graph_y + pad / 2
        };
        if self.canvas.as_ref().is_none_or(|c| (c.w, c.h) != (w, h)) {
            self.canvas = Canvas::new(w, h);
        }
        let (Some(canvas), Some(font)) = (&mut self.canvas, &self.font) else {
            return false;
        };
        canvas.clear();
        for (y, r) in (pad..).step_by(line_h as usize).zip(&rows) {
            canvas.text(font, pad, y, r.color, r.label);
            canvas.text(font, pad + LABEL * char_w, y, WHITE, &r.value);
        }
        if graph_h > 0 {
            canvas.graph(pad, graph_y, inner, graph_h, &self.graph);
        }

        let mut rect: RECT = unsafe { zeroed() };
        let mut origin = POINT { x: 0, y: 0 };
        unsafe {
            if GetClientRect(game, &mut rect) == 0 || rect.right == 0 {
                return false; // minimised or closing
            }
            ClientToScreen(game, &mut origin);
        }
        let m = self.config.margin;
        let (left, top) = (origin.x + m, origin.y + m);
        let right = origin.x + rect.right - w - m;
        let bottom = origin.y + rect.bottom - h - m;
        let (x, y) = match self.config.corner {
            Corner::TopLeft => (left, top),
            Corner::TopRight => (right, top),
            Corner::BottomLeft => (left, bottom),
            Corner::BottomRight => (right, bottom),
        };
        canvas.present(self.window, x, y, self.config.opacity);
        // Borderless games like to put themselves on top; go back above them.
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe { SetWindowPos(self.window, HWND_TOPMOST, 0, 0, 0, 0, flags) };
        true
    }

    fn read_sensors(&mut self) {
        if self
            .sensors_read
            .is_some_and(|t| t.elapsed() < SENSOR_INTERVAL)
        {
            return;
        }
        let want_gpu = self.config.gpu;
        let s = self.sensors.get_or_insert_with(|| Sensors::new(want_gpu));
        self.cpu = s.cpu();
        self.gpu = s.gpu();
        self.ram = sensors::ram_mb();
        self.sensors_read = Some(Instant::now());
    }
}

/// Copy into a fixed-size, zeroed field, always leaving a terminator.
fn copy_text(to: &mut [u16], text: &str) {
    let room = to.len() - 1;
    for (to, from) in to[..room].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
}

fn exclusive_fullscreen() -> bool {
    let mut state = 0;
    unsafe {
        SHQueryUserNotificationState(&mut state) == 0 && state == QUNS_RUNNING_D3D_FULL_SCREEN
    }
}

/// Current time on the same clock as ETW timestamps.
fn now() -> i64 {
    let mut t: FILETIME = unsafe { zeroed() };
    unsafe { GetSystemTimePreciseAsFileTime(&mut t) };
    (t.dwHighDateTime as i64) << 32 | t.dwLowDateTime as i64
}

fn window_process(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    // Store (UWP) games live in a child window owned by another process.
    if pid != 0 && process_name_cached(pid) == "applicationframehost.exe" {
        let mut found = (pid, pid);
        unsafe { EnumChildWindows(window, Some(other_process), &raw mut found as LPARAM) };
        return found.1;
    }
    pid
}

unsafe extern "system" fn other_process(child: HWND, param: LPARAM) -> i32 {
    let found = unsafe { &mut *(param as *mut (u32, u32)) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(child, &mut pid) };
    if pid == 0 || pid == found.0 {
        return 1;
    }
    found.1 = pid;
    0
}

/// The foreground program rarely changes, so remember the last answer.
fn process_name_cached(pid: u32) -> String {
    thread_local!(static LAST: RefCell<(u32, String)> = const { RefCell::new((0, String::new())) });
    LAST.with_borrow_mut(|last| {
        if last.0 != pid {
            *last = (pid, process_name(pid));
        }
        last.1.clone()
    })
}

/// Lower-case file name of a process, or "" if it cannot be read.
fn process_name(pid: u32) -> String {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        // Limited rights: cannot read or touch the process's memory.
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return String::new();
        }
        let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(process);
        ok
    };
    if ok == 0 {
        return String::new();
    }
    let path = String::from_utf16_lossy(&buf[..len as usize]);
    path.rsplit('\\').next().unwrap_or_default().to_lowercase()
}
