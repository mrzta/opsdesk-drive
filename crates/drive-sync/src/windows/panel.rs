//! The small panel that opens when the icon by the clock is clicked.
//!
//! Plain Win32 so it starts quickly and does not need the WinUI app to be open. Text lives in
//! standard static and button controls so Narrator can read it; buttons are owner-drawn only for
//! dark and light colours, and still handle Tab, Space and Enter like ordinary buttons.

use std::{
    cell::{Cell, RefCell},
    ffi::{c_void, OsString},
    fs,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::Sender,
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, Result};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{
                DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWINDOWATTRIBUTE,
            },
            Gdi::{
                BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
                DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_LEFT, DT_NOPREFIX,
                DT_PATH_ELLIPSIS, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawFocusRect, DrawTextW,
                Ellipse, EndPaint, FW_NORMAL, FW_SEMIBOLD, FillRect, FrameRect, GetMonitorInfoW,
                GetStockObject, BACKGROUND_MODE, HBRUSH, HDC, HFONT, HGDIOBJ, InvalidateRect,
                MONITORINFO, MONITOR_DEFAULTTONEAREST, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
                SelectObject, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT, MonitorFromRect,
            },
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
        },
        UI::{
            Controls::{DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED},
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForSystem,
                MDT_EFFECTIVE_DPI, SetProcessDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{
                EnableWindow, GetFocus, GetKeyState, SetFocus, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_SHIFT, VK_TAB,
                VK_UP,
            },
            Shell::{NOTIFYICONIDENTIFIER, ShellExecuteW, Shell_NotifyIconGetRect},
            WindowsAndMessaging::{
                BM_CLICK, BN_CLICKED, BS_OWNERDRAW, CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW,
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos,
                GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, HMENU, HWND_TOPMOST,
                IDC_ARROW, IsChild, IsWindow, IsWindowVisible, LoadCursorW, PostMessageW,
                RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SPI_GETWORKAREA, SW_SHOW, SW_SHOWNORMAL,
                SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetForegroundWindow, SetWindowPos,
                SetWindowTextW, ShowWindow, SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
                WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORSTATIC, WM_DPICHANGED,
                WM_DRAWITEM, WM_ERASEBKGND, WM_KEYDOWN, WM_NCDESTROY, WM_PAINT, WM_SETFONT,
                WM_SETTINGCHANGE, WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE, WS_CHILD,
                WS_EX_CONTROLPARENT, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_TABSTOP,
                WS_VISIBLE,
            },
        },
    },
};

use super::{
    account::log,
    runner::{Event, Shared, State, Status},
    wide,
};
use crate::{
    ignore::Rules,
    settings::Settings,
    status as sync_status,
};

const CLASS: PCWSTR = w!("OpsDeskDrivePanel");
const ID_OPEN_FOLDER: usize = 1;
const ID_SETTINGS: usize = 2;
const ID_PAUSE: usize = 3;
const ID_RECENT_BASE: usize = 100;
const MAX_RECENT: usize = 4;
/// Recent files are found by walking the local folder, without hydrating anything. This cap keeps
/// opening the panel quick even in a very large folder.
const MAX_SCANNED: usize = 4000;
const MAX_DEPTH: usize = 32;
const CLOSE_GUARD: Duration = Duration::from_millis(250);

thread_local! {
    static PANEL: RefCell<Option<Panel>> = const { RefCell::new(None) };
    static LAST_CLOSED: Cell<Option<Instant>> = const { Cell::new(None) };
}
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

struct Recent {
    path: PathBuf,
    label: String,
}

#[derive(Clone, Copy)]
struct Palette {
    background: COLORREF,
    border: COLORREF,
    line: COLORREF,
    text: COLORREF,
    secondary: COLORREF,
    button: COLORREF,
    button_pressed: COLORREF,
    button_border: COLORREF,
    accent: COLORREF,
}

impl Palette {
    fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                background: colour(32, 32, 32),
                border: colour(61, 61, 61),
                line: colour(53, 53, 53),
                text: colour(255, 255, 255),
                secondary: colour(197, 197, 197),
                button: colour(43, 43, 43),
                button_pressed: colour(58, 58, 58),
                button_border: colour(74, 74, 74),
                accent: colour(96, 205, 255),
            }
        } else {
            Self {
                background: colour(249, 249, 249),
                border: colour(217, 217, 217),
                line: colour(229, 229, 229),
                text: colour(26, 26, 26),
                secondary: colour(95, 95, 95),
                button: colour(255, 255, 255),
                button_pressed: colour(234, 234, 234),
                button_border: colour(208, 208, 208),
                accent: colour(0, 103, 192),
            }
        }
    }
}

struct Fonts {
    title: HFONT,
    state: HFONT,
    body: HFONT,
    heading: HFONT,
    button: HFONT,
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in [
            self.title,
            self.state,
            self.body,
            self.heading,
            self.button,
        ] {
            if !font.is_invalid() {
                let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Layout {
    width: i32,
    height: i32,
    header_line_y: i32,
    footer_line_y: i32,
    dot: RECT,
}

struct Panel {
    hwnd: HWND,
    shared: Arc<Shared>,
    events: Sender<Event>,
    dark: bool,
    dpi: u32,
    palette: Palette,
    bg_brush: HBRUSH,
    fonts: Fonts,
    title: HWND,
    state: HWND,
    detail: HWND,
    recent_heading: HWND,
    recent_buttons: Vec<HWND>,
    empty: Option<HWND>,
    open_folder: HWND,
    settings: HWND,
    pause: HWND,
    recent_files: Vec<Recent>,
    focusables: Vec<HWND>,
    controls: Vec<HWND>,
    layout: Layout,
}

impl Drop for Panel {
    fn drop(&mut self) {
        if !self.bg_brush.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.bg_brush.0)) };
        }
    }
}

/// Set Per Monitor V2 DPI awareness before any window exists in this program.
pub fn init_dpi() {
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

/// Open the panel, or close it if it is already open.
pub fn toggle(owner: HWND, shared: Arc<Shared>, events: Sender<Event>) {
    let open = PANEL.with_borrow(|slot| slot.as_ref().map(|panel| panel.hwnd));
    if let Some(hwnd) = open {
        close_async(hwnd);
        return;
    }
    // Clicking the tray icon while the panel is open first deactivates it. Do not let the
    // following button-up open it again.
    if LAST_CLOSED
        .get()
        .is_some_and(|at| at.elapsed() < CLOSE_GUARD)
    {
        return;
    }
    if let Err(err) = open_panel(owner, shared, events) {
        log(&format!("could not open the tray panel: {err:#}"));
    }
}

/// Close the panel if it is open, usually before showing the right-click menu.
pub fn close() {
    let open = PANEL.with_borrow(|slot| slot.as_ref().map(|panel| panel.hwnd));
    if let Some(hwnd) = open {
        close_async(hwnd);
    }
}

/// Update the open panel after the sync state changed.
pub fn refresh() {
    // Shared, since changing a visible text makes Windows ask for its colours right away.
    let hwnd = PANEL.with_borrow(|slot| {
        let panel = slot.as_ref()?;
        panel.apply_status();
        Some(panel.hwnd)
    });
    if let Some(hwnd) = hwnd {
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    }
}

/// Handle keys belonging to the panel before the message loop dispatches them.
pub fn pre_translate(message: &windows::Win32::UI::WindowsAndMessaging::MSG) -> bool {
    let (hwnd, focusables) = PANEL.with_borrow(|slot| match slot.as_ref() {
        Some(panel) => (panel.hwnd, panel.focusables.clone()),
        None => (HWND::default(), Vec::new()),
    });
    if hwnd.0.is_null() {
        return false;
    }
    let belongs = message.hwnd == hwnd
        || unsafe { IsChild(hwnd, message.hwnd).as_bool() };
    if !belongs {
        return false;
    }
    if message.message != WM_KEYDOWN {
        return false;
    }
    let key = message.wParam.0 as u16;
    if key == VK_ESCAPE.0 {
        close_async(hwnd);
        return true;
    }
    if key == VK_RETURN.0 {
        let focus = unsafe { GetFocus() };
        if !focus.0.is_null() {
            unsafe {
                SendMessageW(focus, BM_CLICK, None, None);
            }
        }
        return true;
    }
    if key == VK_TAB.0 || key == VK_DOWN.0 || key == VK_UP.0 {
        if focusables.is_empty() {
            return true;
        }
        let focus = unsafe { GetFocus() };
        let current = focusables.iter().position(|control| control.0 == focus.0);
        let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
        let backwards = key == VK_UP.0 || (key == VK_TAB.0 && shift);
        let next = match (current, backwards) {
            (None, _) => 0,
            (Some(index), false) => (index + 1) % focusables.len(),
            (Some(index), true) => (index + focusables.len() - 1) % focusables.len(),
        };
        unsafe {
            let _ = SetFocus(Some(focusables[next]));
        }
        return true;
    }
    false
}

/// Remove the panel and its Windows handles when the program stops.
pub fn shutdown() {
    let hwnd = PANEL.with_borrow(|slot| slot.as_ref().map(|panel| panel.hwnd));
    if let Some(hwnd) = hwnd
        && unsafe { IsWindow(Some(hwnd)) }.as_bool()
    {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    let old = PANEL.with_borrow_mut(|slot| slot.take());
    drop(old);
}

fn open_panel(owner: HWND, shared: Arc<Shared>, events: Sender<Event>) -> Result<()> {
    let icon = tray_icon_rect(owner);
    let work = work_area(&icon);
    let dpi = monitor_dpi(&icon);
    let dark = is_dark_theme();
    let palette = Palette::for_theme(dark);
    let fonts = fonts_for(dpi);
    let recent_files = shared
        .get()
        .folder
        .as_deref()
        .map(scan_recent_files)
        .unwrap_or_default();

    register_class()?;
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_CONTROLPARENT,
            CLASS,
            w!("OpsDesk Drive"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }?;
    let bg_brush = unsafe { CreateSolidBrush(palette.background) };
    let panel = Panel {
        hwnd,
        shared,
        events,
        dark,
        dpi,
        palette,
        bg_brush,
        fonts,
        title: HWND::default(),
        state: HWND::default(),
        detail: HWND::default(),
        recent_heading: HWND::default(),
        recent_buttons: Vec::new(),
        empty: None,
        open_folder: HWND::default(),
        settings: HWND::default(),
        pause: HWND::default(),
        recent_files,
        focusables: Vec::new(),
        controls: Vec::new(),
        layout: Layout::default(),
    };
    PANEL.set(Some(panel));

    let built = PANEL.with_borrow_mut(|slot| {
        let Some(panel) = slot.as_mut() else {
            bail!("panel closed");
        };
        panel.build_controls()?;
        panel.apply_dwm();
        panel.apply_status();
        panel.layout();
        Ok::<(), anyhow::Error>(())
    });
    if let Err(err) = built {
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        let old = PANEL.with_borrow_mut(|slot| slot.take());
        drop(old);
        return Err(err);
    }

    let (width, height) = PANEL.with_borrow(|slot| {
        slot.as_ref()
            .map(|panel| (panel.layout.width, panel.layout.height))
            .unwrap_or((1, 1))
    });
    let (x, y) = place(&icon, &work, width, height, dpi);
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, width, height, SWP_NOACTIVATE);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    let first = PANEL.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|panel| panel.focusables.first().copied())
    });
    if let Some(first) = first {
        let _ = unsafe { SetFocus(Some(first)) };
    }
    let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
    Ok(())
}

impl Panel {
    fn build_controls(&mut self) -> Result<()> {
        let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
        let static_style = WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | 0x80); // SS_NOPREFIX
        let button_style = WINDOW_STYLE(
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | BS_OWNERDRAW as u32,
        );

        let title = self.label(instance, "OpsDesk Drive", static_style)?;
        set_font(title, self.fonts.title);
        self.title = title;
        let state = self.label(instance, "", static_style)?;
        set_font(state, self.fonts.state);
        self.state = state;
        let detail = self.label(instance, "", static_style)?;
        set_font(detail, self.fonts.body);
        self.detail = detail;
        let recent_heading = self.label(instance, "Recent files", static_style)?;
        set_font(recent_heading, self.fonts.heading);
        self.recent_heading = recent_heading;
        self.controls.extend([
            self.title,
            self.state,
            self.detail,
            self.recent_heading,
        ]);

        let labels: Vec<String> = self
            .recent_files
            .iter()
            .map(|recent| format!("Open {}", recent.label))
            .collect();
        for (index, label) in labels.into_iter().enumerate() {
            let button = self.button(instance, &label, button_style, ID_RECENT_BASE + index)?;
            set_font(button, self.fonts.button);
            self.recent_buttons.push(button);
            self.focusables.push(button);
            self.controls.push(button);
        }
        if self.recent_files.is_empty() {
            let empty = self.label(instance, "No recent files yet.", static_style)?;
            set_font(empty, self.fonts.body);
            self.empty = Some(empty);
            self.controls.push(empty);
        }

        self.open_folder = self.button(instance, "Open folder", button_style, ID_OPEN_FOLDER)?;
        self.settings = self.button(instance, "Settings", button_style, ID_SETTINGS)?;
        self.pause = self.button(instance, "Pause", button_style, ID_PAUSE)?;
        for button in [self.open_folder, self.settings, self.pause] {
            set_font(button, self.fonts.button);
            self.focusables.push(button);
            self.controls.push(button);
        }
        Ok(())
    }

    fn label(&self, instance: HINSTANCE, text: &str, style: WINDOW_STYLE) -> Result<HWND> {
        create_child(
            self.hwnd,
            instance,
            w!("STATIC"),
            text,
            style,
            None,
        )
    }

    fn button(
        &self,
        instance: HINSTANCE,
        text: &str,
        style: WINDOW_STYLE,
        id: usize,
    ) -> Result<HWND> {
        create_child(
            self.hwnd,
            instance,
            w!("BUTTON"),
            text,
            style,
            Some(id),
        )
    }

    fn apply_status(&self) {
        let status = self.shared.get();
        let (headline, detail) = status_words(&status);
        set_text(self.state, &headline);
        set_text(self.detail, &detail);
        let pause = if status.state == State::Paused {
            "Resume updates"
        } else {
            "Pause updates"
        };
        set_text(self.pause, pause);
        // The settings pause it, and would do so again.
        let _ = unsafe { EnableWindow(self.pause, !status.waiting) };
        let _ = unsafe { InvalidateRect(Some(self.pause), None, true) };
    }

    fn layout(&mut self) {
        let scale = self.dpi.max(96) as f32 / 96.0;
        let px = |value: f32| -> i32 { (value * scale).round() as i32 };
        let rect = |left: i32, top: i32, right: i32, bottom: i32| RECT {
            left,
            top,
            right,
            bottom,
        };

        let width = px(360.0);
        let pad = px(16.0);
        let right = width - pad;

        let title = rect(pad, px(14.0), right, px(36.0));
        let dot_size = px(10.0).max(8);
        let dot_top = px(47.0);
        let dot = rect(pad, dot_top, pad + dot_size, dot_top + dot_size);
        let state_left = pad + dot_size + px(8.0);
        let state = rect(state_left, px(42.0), right, px(62.0));
        let detail = rect(state_left, px(64.0), right, px(98.0));
        let header_line_y = px(104.0);
        let recent_heading = rect(pad, px(114.0), right, px(132.0));

        let mut y = px(138.0);
        let row_height = px(34.0);
        let row_gap = px(4.0);
        let content_bottom = if self.recent_files.is_empty() {
            let height = px(28.0);
            if let Some(empty) = self.empty {
                place_child(empty, rect(pad, y, right, y + height));
            }
            y + height
        } else {
            for button in &self.recent_buttons {
                place_child(*button, rect(pad, y, right, y + row_height));
                y += row_height + row_gap;
            }
            y - row_gap
        };

        let footer_line_y = content_bottom + px(10.0);
        let footer_y = footer_line_y + px(12.0);
        let button_height = px(30.0);
        let gap = px(8.0);
        let action_width = ((right - pad - 2 * gap) / 3).max(1);
        let open_folder = rect(pad, footer_y, pad + action_width, footer_y + button_height);
        let settings = rect(
            pad + action_width + gap,
            footer_y,
            pad + 2 * action_width + gap,
            footer_y + button_height,
        );
        let pause = rect(
            pad + 2 * (action_width + gap),
            footer_y,
            right,
            footer_y + button_height,
        );
        let height = footer_y + button_height + px(16.0);

        place_child(self.title, title);
        place_child(self.state, state);
        place_child(self.detail, detail);
        place_child(self.recent_heading, recent_heading);
        place_child(self.open_folder, open_folder);
        place_child(self.settings, settings);
        place_child(self.pause, pause);
        self.layout = Layout {
            width,
            height,
            header_line_y,
            footer_line_y,
            dot,
        };
    }

    fn set_fonts(&mut self, new_fonts: Fonts) {
        set_font(self.title, new_fonts.title);
        set_font(self.state, new_fonts.state);
        set_font(self.detail, new_fonts.body);
        set_font(self.recent_heading, new_fonts.heading);
        for button in &self.recent_buttons {
            set_font(*button, new_fonts.button);
        }
        if let Some(empty) = self.empty {
            set_font(empty, new_fonts.body);
        }
        set_font(self.open_folder, new_fonts.button);
        set_font(self.settings, new_fonts.button);
        set_font(self.pause, new_fonts.button);
        let old = std::mem::replace(&mut self.fonts, new_fonts);
        drop(old);
    }

    fn set_palette(&mut self, dark: bool) {
        let palette = Palette::for_theme(dark);
        let brush = unsafe { CreateSolidBrush(palette.background) };
        let old = std::mem::replace(&mut self.bg_brush, brush);
        if !old.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(old.0)) };
        }
        self.palette = palette;
        self.dark = dark;
    }

    fn apply_dwm(&self) {
        let dark: i32 = if self.dark { 1 } else { 0 };
        let pointer = &dark as *const i32 as *const c_void;
        let size = size_of::<i32>() as u32;
        let corner: i32 = DWMWCP_ROUND.0;
        unsafe {
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                pointer,
                size,
            );
            // Windows 10 before 20H2 used attribute 19 for the same thing.
            let _ = DwmSetWindowAttribute(self.hwnd, DWMWINDOWATTRIBUTE(19), pointer, size);
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const i32 as *const c_void,
                size,
            );
        }
    }

    fn paint(&self, hdc: HDC) {
        let mut client = RECT::default();
        if unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            return;
        }
        unsafe {
            FillRect(hdc, &client, self.bg_brush);
            let border = px(1.0, self.dpi).max(1);
            let width = client.right.max(1);
            let height = client.bottom.max(1);
            fill_colour(
                hdc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: border,
                },
                self.palette.border,
            );
            fill_colour(
                hdc,
                &RECT {
                    left: 0,
                    top: height - border,
                    right: width,
                    bottom: height,
                },
                self.palette.border,
            );
            fill_colour(
                hdc,
                &RECT {
                    left: 0,
                    top: 0,
                    right: border,
                    bottom: height,
                },
                self.palette.border,
            );
            fill_colour(
                hdc,
                &RECT {
                    left: width - border,
                    top: 0,
                    right: width,
                    bottom: height,
                },
                self.palette.border,
            );
            let line = self.layout.header_line_y;
            fill_colour(
                hdc,
                &RECT {
                    left: 0,
                    top: line,
                    right: width,
                    bottom: line + border,
                },
                self.palette.line,
            );
            let line = self.layout.footer_line_y;
            fill_colour(
                hdc,
                &RECT {
                    left: 0,
                    top: line,
                    right: width,
                    bottom: line + border,
                },
                self.palette.line,
            );
            draw_dot(hdc, self.layout.dot, state_colour(self.shared.get().overall().0));
        }
    }
}

/// Look at the open panel. `None` if there is none, or while it is being changed: Windows can ask
/// for drawing in the middle of that, and a panic there would end the whole program. What is drawn
/// then is drawn again after the change.
fn read<T>(look: impl FnOnce(&Panel) -> T) -> Option<T> {
    PANEL.with(|slot| slot.try_borrow().ok()?.as_ref().map(look))
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut paint) };
            read(|panel| panel.paint(hdc));
            let _ = unsafe { EndPaint(hwnd, &paint) };
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let control = HWND(lparam.0 as *mut c_void);
            let brush = read(|panel| {
                let secondary = panel.detail == control || panel.empty == Some(control);
                let colour = if secondary {
                    panel.palette.secondary
                } else {
                    panel.palette.text
                };
                unsafe {
                    SetTextColor(hdc, colour);
                    SetBkColor(hdc, panel.palette.background);
                    SetBkMode(hdc, TRANSPARENT);
                }
                LRESULT(panel.bg_brush.0 as isize)
            });
            brush.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, message, wparam, lparam) })
        }
        WM_DRAWITEM => draw_item(lparam),
        WM_COMMAND => {
            command(hwnd, wparam);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xffff) as u32 == WA_INACTIVE
                && unsafe { IsWindowVisible(hwnd) }.as_bool()
            {
                close_async(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            let old = PANEL.with_borrow_mut(|slot| slot.take());
            LAST_CLOSED.set(Some(Instant::now()));
            drop(old);
            result
        }
        WM_DPICHANGED => {
            on_dpi_changed(hwnd, wparam, lparam);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            update_theme(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn command(hwnd: HWND, wparam: WPARAM) {
    let id = wparam.0 & 0xffff;
    let code = ((wparam.0 >> 16) & 0xffff) as u32;
    if code != BN_CLICKED {
        return;
    }
    enum Action {
        Open(PathBuf),
        OpenFolder,
        Settings,
        Pause(bool),
    }
    let action = PANEL.with_borrow(|slot| {
        let panel = slot.as_ref()?;
        if id >= ID_RECENT_BASE {
            let index = id - ID_RECENT_BASE;
            panel
                .recent_files
                .get(index)
                .map(|recent| Action::Open(recent.path.clone()))
        } else {
            match id {
                ID_OPEN_FOLDER => Some(Action::OpenFolder),
                ID_SETTINGS => Some(Action::Settings),
                ID_PAUSE => Some(Action::Pause(panel.shared.get().state != State::Paused)),
                _ => None,
            }
        }
    });
    let Some(action) = action else {
        return;
    };
    match action {
        Action::Open(path) => {
            close_async(hwnd);
            open_path(&path);
        }
        Action::OpenFolder => {
            close_async(hwnd);
            let folder = PANEL.with_borrow(|slot| {
                slot.as_ref().and_then(|panel| panel.shared.get().folder.clone())
            });
            if let Some(folder) = folder {
                open_path(&folder);
            }
        }
        Action::Settings => {
            close_async(hwnd);
            if let Ok(exe) = std::env::current_exe() {
                open_path(&exe.with_file_name("OpsDeskDrive.exe"));
            }
        }
        Action::Pause(on) => {
            let events = PANEL.with_borrow(|slot| slot.as_ref().map(|panel| panel.events.clone()));
            if let Some(events) = events {
                let _ = events.send(Event::SetPaused(on));
            }
        }
    }
}

fn draw_item(lparam: LPARAM) -> LRESULT {
    let item = unsafe { &*(lparam.0 as *const DRAWITEMSTRUCT) };
    let info = read(|panel| (panel.palette, panel.fonts.button, panel.dpi));
    let Some((palette, font, dpi)) = info else {
        return LRESULT(0);
    };
    let selected = item.itemState.0 & ODS_SELECTED.0 != 0;
    let disabled = item.itemState.0 & ODS_DISABLED.0 != 0;
    let focused = item.itemState.0 & ODS_FOCUS.0 != 0;
    let recent = item.CtlID as usize >= ID_RECENT_BASE;
    let rect = item.rcItem;
    unsafe {
        let background = if selected {
            palette.button_pressed
        } else {
            palette.button
        };
        fill_colour(item.hDC, &rect, background);
        frame_colour(
            item.hDC,
            &rect,
            if focused {
                palette.accent
            } else {
                palette.button_border
            },
        );
        let length = GetWindowTextLengthW(item.hwndItem);
        if length > 0 {
            let mut text = vec![0u16; length as usize + 1];
            let copied = GetWindowTextW(item.hwndItem, &mut text).max(0) as usize;
            text.truncate(copied);
            let old_font = SelectObject(item.hDC, HGDIOBJ(font.0));
            let old_mode = SetBkMode(item.hDC, TRANSPARENT);
            let old_colour = SetTextColor(
                item.hDC,
                if disabled {
                    palette.secondary
                } else {
                    palette.text
                },
            );
            let pad = px(10.0, dpi);
            let mut text_rect = RECT {
                left: rect.left + pad,
                top: rect.top + px(2.0, dpi),
                right: rect.right - pad,
                bottom: rect.bottom - px(2.0, dpi),
            };
            let flags = if recent {
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_PATH_ELLIPSIS
            } else {
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX
            };
            DrawTextW(item.hDC, &mut text, &mut text_rect, flags);
            SelectObject(item.hDC, old_font);
            let _ = SetBkMode(item.hDC, BACKGROUND_MODE(old_mode as u32));
            let _ = SetTextColor(item.hDC, old_colour);
        }
        if focused {
            let inset = px(3.0, dpi);
            let focus = RECT {
                left: rect.left + inset,
                top: rect.top + inset,
                right: rect.right - inset,
                bottom: rect.bottom - inset,
            };
            let _ = DrawFocusRect(item.hDC, &focus);
        }
    }
    LRESULT(1)
}

fn on_dpi_changed(hwnd: HWND, wparam: WPARAM, lparam: LPARAM) {
    let dpi = ((wparam.0 & 0xffff) as u32).max(96);
    let mut suggested = unsafe { *(lparam.0 as *const RECT) };
    let size = PANEL.with_borrow_mut(|slot| {
        let panel = slot.as_mut()?;
        panel.dpi = dpi;
        let fonts = fonts_for(dpi);
        panel.set_fonts(fonts);
        panel.layout();
        Some((panel.layout.width, panel.layout.height, panel.controls.clone()))
    });
    if let Some((width, height, controls)) = size {
        suggested.right = suggested.left + width;
        suggested.bottom = suggested.top + height;
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                suggested.left,
                suggested.top,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            let _ = InvalidateRect(Some(hwnd), None, true);
            for control in controls {
                let _ = InvalidateRect(Some(control), None, true);
            }
        }
    }
}

fn update_theme(hwnd: HWND) {
    let dark = is_dark_theme();
    let controls = PANEL.with_borrow_mut(|slot| {
        let panel = slot.as_mut()?;
        if panel.dark == dark {
            return None;
        }
        panel.set_palette(dark);
        Some(panel.controls.clone())
    });
    if let Some(controls) = controls {
        read(Panel::apply_dwm);
        let _ = unsafe { InvalidateRect(Some(hwnd), None, true) };
        for control in controls {
            let _ = unsafe { InvalidateRect(Some(control), None, true) };
        }
    }
}

fn register_class() -> Result<()> {
    if CLASS_REGISTERED.load(Ordering::Acquire) {
        return Ok(());
    }
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
    let mut class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
        lpfnWndProc: Some(on_message),
        hInstance: instance,
        lpszClassName: CLASS,
        ..Default::default()
    };
    if let Ok(cursor) = unsafe { LoadCursorW(None, IDC_ARROW) } {
        class.hCursor = cursor;
    }
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        bail!("could not register the tray panel window");
    }
    CLASS_REGISTERED.store(true, Ordering::Release);
    Ok(())
}

fn create_child(
    parent: HWND,
    instance: HINSTANCE,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    id: Option<usize>,
) -> Result<HWND> {
    let text = wide(text);
    let menu = id.map(|id| HMENU(id as *mut c_void));
    Ok(unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(text.as_ptr()),
            style,
            0,
            0,
            1,
            1,
            Some(parent),
            menu,
            Some(instance),
            None,
        )
    }?)
}

fn place_child(child: HWND, rect: RECT) {
    if child.0.is_null() {
        return;
    }
    let _ = unsafe {
        SetWindowPos(
            child,
            None,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

fn set_font(control: HWND, font: HFONT) {
    if control.0.is_null() {
        return;
    }
    unsafe {
        SendMessageW(
            control,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

fn set_text(control: HWND, text: &str) {
    if control.0.is_null() {
        return;
    }
    let text = wide(text);
    let _ = unsafe { SetWindowTextW(control, PCWSTR(text.as_ptr())) };
}

fn close_async(hwnd: HWND) {
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

fn open_path(path: &Path) {
    let path = wide(path);
    let path = PCWSTR(path.as_ptr());
    let _ = unsafe { ShellExecuteW(None, w!("open"), path, None, None, SW_SHOWNORMAL) };
}

fn fonts_for(dpi: u32) -> Fonts {
    let scale = dpi.max(96) as f32 / 96.0;
    let font = |size: f32, weight: u32| {
        let height = -((size * scale).round() as i32).max(6);
        unsafe {
            CreateFontW(
                height,
                0,
                0,
                0,
                weight as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH.0 as u32,
                w!("Segoe UI"),
            )
        }
    };
    Fonts {
        title: font(18.0, FW_SEMIBOLD.0),
        state: font(15.0, FW_SEMIBOLD.0),
        body: font(13.0, FW_NORMAL.0),
        heading: font(12.0, FW_SEMIBOLD.0),
        button: font(13.0, FW_NORMAL.0),
    }
}

fn status_words(status: &Status) -> (String, String) {
    let (overall, message) = status.overall();
    // Shared folders and backups make these differ. The files in the drive itself are up to date then.
    if overall != status.state {
        if status.shared.iter().any(|folder| folder.state == overall) {
            let headline = match overall {
                State::OlderCopy => "The server went back in time",
                State::Problem => "A shared folder needs attention",
                _ => "Updating",
            };
            return (headline.to_string(), message);
        }
        let headline = if overall == State::Problem { "Backup needs attention" } else { "Backing up" };
        let left = status.backup.as_ref().map_or(0, |backup| backup.files_left);
        let detail = match (overall, left) {
            (State::Problem, _) => message,
            (_, 1) => "1 file left to back up.".to_string(),
            _ => format!("{left} files left to back up."),
        };
        return (headline.to_string(), detail);
    }
    let headline = match status.state {
        State::Starting => "Getting ready",
        State::Syncing => "Updating",
        State::UpToDate if status.files_left > 0 => "Waiting to upload",
        State::UpToDate => "Up to date",
        State::Paused => "Paused",
        State::NeedsAttention | State::DeletedElsewhere => "Many files were deleted",
        State::OlderCopy => "The server went back in time",
        State::Problem => "Could not update",
    };
    let left = |count: usize| {
        if count == 1 {
            "1 file left to upload.".to_string()
        } else {
            format!("{count} files left to upload.")
        }
    };
    let detail = match status.state {
        State::Problem => sync_status::plain(&status.message),
        State::NeedsAttention => {
            "Right-click the icon to delete them everywhere or put them back.".to_string()
        }
        State::DeletedElsewhere => {
            "On another device. Right-click the icon to keep them or to remove them here too.".to_string()
        }
        State::OlderCopy => status.message.clone(),
        State::Starting => "Getting your drive ready.".to_string(),
        State::Syncing if status.files_left > 0 => left(status.files_left),
        State::Syncing => "Updating your files.".to_string(),
        State::UpToDate if status.files_left > 0 => left(status.files_left),
        State::UpToDate => "Your files are up to date.".to_string(),
        State::Paused if status.waiting => format!("{}.", status.message),
        State::Paused if status.files_left > 0 => {
            format!("Updates are paused. {}", left(status.files_left))
        }
        State::Paused => "Updates are paused.".to_string(),
    };
    (headline.to_string(), detail)
}

fn state_colour(state: State) -> COLORREF {
    match state {
        State::UpToDate => colour(22, 163, 74),
        State::Starting | State::Syncing => colour(14, 165, 233),
        State::Paused => colour(120, 120, 120),
        State::NeedsAttention | State::DeletedElsewhere | State::OlderCopy => colour(217, 119, 6),
        State::Problem => colour(220, 38, 38),
    }
}

fn is_dark_theme() -> bool {
    let mut value = 1u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    result.0 == 0 && value == 0
}

fn tray_icon_rect(owner: HWND) -> RECT {
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: owner,
        uID: 1,
        ..Default::default()
    };
    if let Ok(rect) = unsafe { Shell_NotifyIconGetRect(&id) }
        && rect.right > rect.left
        && rect.bottom > rect.top
    {
        return rect;
    }
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) }.is_ok() {
        RECT {
            left: point.x - 8,
            top: point.y - 8,
            right: point.x + 8,
            bottom: point.y + 8,
        }
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1,
            bottom: 1,
        }
    }
}

fn work_area(icon: &RECT) -> RECT {
    let monitor = unsafe { MonitorFromRect(icon, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return info.rcWork;
    }
    let mut work = RECT::default();
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    if work.right <= work.left || work.bottom <= work.top {
        work = RECT {
            left: 0,
            top: 0,
            right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1),
            bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1),
        };
    }
    work
}

fn monitor_dpi(icon: &RECT) -> u32 {
    let monitor = unsafe { MonitorFromRect(icon, MONITOR_DEFAULTTONEAREST) };
    let (mut x, mut y) = (0u32, 0u32);
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok()
        && x >= 96
    {
        return x;
    }
    unsafe { GetDpiForSystem() }.max(96)
}

fn place(icon: &RECT, work: &RECT, width: i32, height: i32, dpi: u32) -> (i32, i32) {
    let gap = px(8.0, dpi).max(4);
    let mut x = icon.right - width;
    let mut y = icon.top - height - gap;
    if y < work.top + gap {
        y = icon.bottom + gap;
    }
    let min_x = work.left + gap;
    let max_x = (work.right - width - gap).max(min_x);
    let min_y = work.top + gap;
    let max_y = (work.bottom - height - gap).max(min_y);
    x = x.clamp(min_x, max_x);
    y = y.clamp(min_y, max_y);
    (x, y)
}

fn scan_recent_files(root: &Path) -> Vec<Recent> {
    let rules = Rules::from_settings(&Settings::load());
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut seen = 0usize;
    while seen < MAX_SCANNED {
        let Some((dir, depth)) = pending.pop() else {
            break;
        };
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(verbatim_path(&dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen >= MAX_SCANNED {
                break;
            }
            seen += 1;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = dir.join(entry.file_name());
            if file_type.is_dir() {
                pending.push((path, depth + 1));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if rules.ignores(relative, false) {
                continue;
            }
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            let modified = metadata.modified().unwrap_or(UNIX_EPOCH);
            found.push((modified, path));
        }
    }
    found.sort_by(|(at, path), (bt, other)| bt.cmp(at).then_with(|| path.cmp(other)));
    found
        .into_iter()
        .take(MAX_RECENT)
        .map(|(_, path)| {
            let relative = path.strip_prefix(root).unwrap_or(path.as_path());
            let label = if relative.as_os_str().is_empty() {
                path.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                relative.to_string_lossy().into_owned()
            };
            Recent { path, label }
        })
        .collect()
}

fn verbatim_path(path: &Path) -> PathBuf {
    let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    match crate::names::verbatim(&wide) {
        Some(wide) => OsString::from_wide(&wide).into(),
        None => path.to_path_buf(),
    }
}

fn px(logical: f32, dpi: u32) -> i32 {
    (logical * dpi.max(96) as f32 / 96.0).round() as i32
}

fn colour(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | ((green as u32) << 8) | ((blue as u32) << 16))
}

unsafe fn fill_colour(hdc: HDC, rect: &RECT, colour: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(colour);
        if !brush.is_invalid() {
            FillRect(hdc, rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
}

unsafe fn frame_colour(hdc: HDC, rect: &RECT, colour: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(colour);
        if !brush.is_invalid() {
            FrameRect(hdc, rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
}

unsafe fn draw_dot(hdc: HDC, rect: RECT, colour: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(colour);
        if brush.is_invalid() {
            return;
        }
        let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
        let null_pen = GetStockObject(NULL_PEN);
        let old_pen = SelectObject(hdc, null_pen);
        let _ = Ellipse(hdc, rect.left, rect.top, rect.right, rect.bottom);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use uuid::Uuid;

    use super::*;

    fn status(state: State, message: &str, files_left: usize) -> Status {
        Status {
            state,
            message: message.to_string(),
            waiting: false,
            activity: VecDeque::new(),
            folder: None,
            files_left,
            shared: Vec::new(),
            backup: None,
        }
    }

    /// Windows draws the visible texts while they are being changed, which asks the panel for its
    /// colours in the middle of the update.
    #[test]
    fn an_open_panel_survives_every_kind_of_update() {
        let shared = Arc::new(Shared::new(|| {}));
        let (events, _received) = std::sync::mpsc::channel();
        open_panel(HWND::default(), shared.clone(), events).unwrap();
        let hwnd = PANEL.with_borrow(|slot| slot.as_ref().unwrap().hwnd);
        assert!(unsafe { IsWindowVisible(hwnd) }.as_bool());

        for (state, message) in [
            (State::Syncing, "Updating"),
            (State::Paused, "Paused"),
            (State::Problem, "Cannot sync"),
            (State::UpToDate, "Up to date"),
        ] {
            shared.set(state, message);
            refresh();
            let (headline, _) = status_words(&shared.get());
            let control = PANEL.with_borrow(|slot| slot.as_ref().unwrap().state);
            let mut text = [0u16; 100];
            let length = unsafe { GetWindowTextW(control, &mut text) } as usize;
            assert_eq!(String::from_utf16_lossy(&text[..length]), headline);
        }

        // Moving to a screen with another scale, and switching between light and dark.
        let place = RECT { left: 0, top: 0, right: 400, bottom: 400 };
        let dpi = WPARAM(144 | (144 << 16));
        let place = LPARAM(&raw const place as isize);
        unsafe { SendMessageW(hwnd, WM_DPICHANGED, Some(dpi), Some(place)) };
        PANEL.with_borrow_mut(|slot| {
            let panel = slot.as_mut().unwrap();
            assert_eq!(panel.dpi, 144);
            panel.dark = !panel.dark;
        });
        unsafe { SendMessageW(hwnd, WM_SETTINGCHANGE, None, None) };

        shutdown();
        assert!(PANEL.with_borrow(|slot| slot.is_none()));
    }

    #[test]
    fn a_backup_that_needs_attention_is_shown() {
        let mut status = status(State::UpToDate, "Up to date", 0);
        status.backup = Some(crate::windows::backup::Status { files_left: 3, ..Default::default() });
        assert_eq!(status_words(&status).1, "3 files left to back up.");
        let problem = Some("The backup settings cannot be read.".to_string());
        status.backup = Some(crate::windows::backup::Status { problem, ..Default::default() });
        let (title, detail) = status_words(&status);
        assert_eq!(title, "Backup needs attention");
        assert_eq!(detail, "The backup settings cannot be read.");
    }

    #[test]
    fn status_words_are_plain_and_show_files_left() {
        let (title, detail) = status_words(&status(
            State::Problem,
            "Cannot sync: error sending request for url (https://secret.example) secret-detail",
            0,
        ));
        assert_eq!(title, "Could not update");
        assert_eq!(
            detail,
            "Cannot reach the server. Syncing will carry on when it can."
        );
        let (title, detail) = status_words(&status(State::UpToDate, "Up to date", 2));
        assert_eq!(title, "Waiting to upload");
        assert_eq!(detail, "2 files left to upload.");
        let (title, detail) = status_words(&status(State::Paused, "Paused", 0));
        assert_eq!(title, "Paused");
        assert_eq!(detail, "Updates are paused.");
        // With a shared folder, and not about backups.
        for (state, message, words) in [
            (State::OlderCopy, "It is older.", ("The server went back in time", "It is older.")),
            (State::Problem, "1 file is only on this PC.", ("A shared folder needs attention", "Family: 1 file is only on this PC.")),
            (State::Syncing, "Updating files", ("Updating", "Updating Family")),
            (State::UpToDate, "Up to date", ("Up to date", "Your files are up to date.")),
        ] {
            let mut status = status(State::UpToDate, "Up to date", 0);
            let (name, message) = ("Family".to_string(), message.to_string());
            status.shared.push(crate::windows::shared::FolderStatus { id: Uuid::new_v4(), name, folder: None, state, message });
            let (title, detail) = status_words(&status);
            assert_eq!((title.as_str(), detail.as_str()), words);
        }
    }

    #[test]
    fn recent_files_skip_ignored_names_and_keep_nested_paths() {
        let root = std::env::temp_dir().join(format!("opsdesk-panel-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("Docs")).unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("Docs").join("b.txt"), b"b").unwrap();
        fs::write(root.join("desktop.ini"), b"x").unwrap();
        fs::write(root.join("~$draft.docx"), b"x").unwrap();
        let mut labels: Vec<String> = scan_recent_files(&root)
            .into_iter()
            .map(|recent| recent.label)
            .collect();
        labels.sort();
        assert_eq!(
            labels,
            vec!["Docs\\b.txt".to_string(), "a.txt".to_string()]
        );
        fs::remove_dir_all(root).unwrap();
    }
}
