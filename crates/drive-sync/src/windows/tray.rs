//! The icon by the clock and its menu.

use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::{Path, PathBuf},
    sync::{mpsc::Sender, Arc},
};

use anyhow::{bail, Context, Result};
use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::{DataExchange::COPYDATASTRUCT, LibraryLoader::GetModuleHandleW},
        UI::{
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
                NIM_MODIFY, NOTIFYICONDATAW, NIN_BALLOONUSERCLICK, ShellExecuteW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
                DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos,
                GetMessageW, PostMessageW, PostQuitMessage, RegisterClassW,
                RegisterWindowMessageW, SendMessageTimeoutW, SetForegroundWindow, TrackPopupMenu,
                TranslateMessage, HICON, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, SMTO_ABORTIFHUNG,
                SW_SHOWNORMAL, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WINDOW_EX_STYLE,
                WINDOW_STYLE, WM_APP, WM_CLOSE, WM_COPYDATA, WM_DESTROY,
                WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
            },
        },
    },
};

use super::{
    backup::{Message, Request},
    icon,
    notify::Notification,
    panel,
    runner::{Event, Shared, State},
    wide,
};

const CLASS: PCWSTR = w!("OpsDeskDriveSync");
const WM_TRAY: u32 = WM_APP + 1;
const WM_STATUS: u32 = WM_APP + 2;
/// A request from another copy of the program, with `SYNC`, `PAUSE` or `RESUME` as its parameter.
const WM_REQUEST: u32 = WM_APP + 3;

const OPEN: usize = 1;
const SYNC: usize = 2;
const PAUSE: usize = 3;
const SETTINGS: usize = 4;
const QUIT: usize = 5;
const RESUME: usize = 6;
const DELETE_EVERYWHERE: usize = 7;
const PUT_BACK: usize = 8;
const REMOVE_HERE: usize = 10;
const KEEP_HERE: usize = 11;
const ACCEPT_OLDER: usize = 9;

/// What `WM_COPYDATA` asks for, with a path as its data. The number shown is in the higher bits.
const BACKUP_ON: usize = 1;
const BACKUP_OFF: usize = 2;
const BACKUP_REMOVE: usize = 3;
const BACKUP_KEEP: usize = 4;

struct Tray {
    shared: Arc<Shared>,
    events: Sender<Event>,
    icon: Option<(State, HICON)>,
    /// Sent by Windows when the taskbar restarts and has forgotten all icons.
    taskbar_created: u32,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    /// Whether the button now held down is the second press of a double-click.
    static DOUBLE_CLICK: Cell<bool> = const { Cell::new(false) };
}

/// A handle that other threads may use to post messages.
#[derive(Clone, Copy)]
pub struct Window(isize);

impl Window {
    fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }

    pub fn create() -> Result<Self> {
        panel::init_dpi();
        unsafe {
            let instance = GetModuleHandleW(None)?.into();
            let class = WNDCLASSW {
                lpfnWndProc: Some(on_message),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                CLASS,
                w!("OpsDesk Drive"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            Ok(Self(hwnd.0 as isize))
        }
    }

    pub fn status_changed(self) {
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_STATUS, WPARAM(0), LPARAM(0)) };
    }

    /// Show a tray balloon with a click target for opening the local folder.
    pub fn notify(self, notification: Notification) {
        let mut data = self.icon_data();
        data.uFlags = NIF_INFO;
        data.uCallbackMessage = WM_TRAY;
        data.dwInfoFlags = NIIF_INFO;
        let title = wide(notification.title);
        let len = (title.len() - 1).min(data.szInfoTitle.len() - 1);
        data.szInfoTitle[..len].copy_from_slice(&title[..len]);
        let message = wide(notification.message);
        let len = (message.len() - 1).min(data.szInfo.len() - 1);
        data.szInfo[..len].copy_from_slice(&message[..len]);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    /// Show the icon and handle clicks until asked to quit.
    pub fn run(self, shared: Arc<Shared>, events: Sender<Event>) {
        let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        TRAY.set(Some(Tray {
            shared,
            events,
            icon: None,
            taskbar_created,
        }));
        self.refresh();
        let mut message = MSG::default();
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
            if panel::pre_translate(&message) {
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        panel::shutdown();
        TRAY.set(None);
    }

    fn refresh(self) {
        TRAY.with(|tray| {
            let Ok(mut tray) = tray.try_borrow_mut() else {
                // Asked again while the icon is being drawn: once more afterwards.
                let hwnd = Some(self.hwnd());
                let _ = unsafe { PostMessageW(hwnd, WM_STATUS, WPARAM(0), LPARAM(0)) };
                return;
            };
            let Some(tray) = tray.as_mut() else { return };
            let status = tray.shared.get();
            let (state, message) = status.overall();
            let old = tray.icon.take_if(|(shown, _)| *shown != state);
            if tray.icon.is_none() {
                let colour = match state {
                    State::UpToDate => [22, 163, 74],
                    State::Starting | State::Syncing => [14, 165, 233],
                    State::Paused => [120, 120, 120],
                    State::NeedsAttention | State::DeletedElsewhere | State::OlderCopy => [217, 119, 6],
                    State::Problem => [220, 38, 38],
                };
                tray.icon = icon::load(colour).ok().map(|icon| (state, icon));
            }
            let mut data = self.icon_data();
            data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
            data.uCallbackMessage = WM_TRAY;
            data.hIcon = tray.icon.map(|(_, icon)| icon).unwrap_or_default();
            let tip = wide(format!("OpsDesk Drive: {message}"));
            let len = (tip.len() - 1).min(data.szTip.len() - 1);
            data.szTip[..len].copy_from_slice(&tip[..len]);
            unsafe {
                if !Shell_NotifyIconW(NIM_MODIFY, &data).as_bool() {
                    let _ = Shell_NotifyIconW(NIM_ADD, &data);
                }
                if let Some((_, icon)) = old {
                    let _ = DestroyIcon(icon);
                }
            }
        });
        panel::refresh();
    }

    fn icon_data(self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd(),
            uID: 1,
            ..Default::default()
        }
    }

    fn show_menu(self) -> Result<()> {
        panel::close();
        // Not held while the menu is open, since messages keep arriving.
        let (status, events) = TRAY
            .with_borrow(|tray| tray.as_ref().map(|t| (t.shared.get(), t.events.clone())))
            .context("closing")?;
        let paused = status.state == State::Paused;
        let choice = unsafe {
            let menu = CreatePopupMenu()?;
            let add = |id: usize, text: &str| {
                // `&` would underline the next letter.
                let mut text: String = text.replace('&', "&&").chars().take(90).collect();
                if text.is_empty() {
                    text.push(' ');
                }
                let flags = if id == 0 { MF_STRING | MF_GRAYED } else { MF_STRING };
                AppendMenuW(menu, flags, id, PCWSTR(wide(text).as_ptr()))
            };
            let line = || AppendMenuW(menu, MF_SEPARATOR, 0, None);
            add(0, &status.overall().1)?;
            line()?;
            add(OPEN, "Open folder")?;
            if status.state == State::NeedsAttention {
                line()?;
                add(DELETE_EVERYWHERE, "Delete them everywhere")?;
                add(PUT_BACK, "Put them back")?;
            }
            if status.state == State::DeletedElsewhere {
                line()?;
                add(KEEP_HERE, "Keep them and store them again")?;
                add(REMOVE_HERE, "Remove them from this PC too")?;
            }
            add(SYNC, "Update now")?;
            // The settings pause it, and would do so again.
            let pause = if status.waiting { 0 } else { PAUSE };
            add(pause, if paused { "Resume updates" } else { "Pause updates" })?;
            if !status.activity.is_empty() {
                line()?;
                add(0, "Recent activity")?;
                for entry in &status.activity {
                    add(0, entry)?;
                }
            }
            line()?;
            add(SETTINGS, "Settings")?;
            add(QUIT, "Quit")?;
            let mut at = POINT::default();
            GetCursorPos(&mut at)?;
            // Without this the menu does not close when clicking elsewhere.
            let _ = SetForegroundWindow(self.hwnd());
            let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
            let choice = TrackPopupMenu(menu, flags, at.x, at.y, None, self.hwnd(), None);
            DestroyMenu(menu)?;
            choice.0 as usize
        };
        match choice {
            OPEN => self.open_folder(),
            SYNC => self.request(SYNC),
            PAUSE => self.request(if paused { RESUME } else { PAUSE }),
            DELETE_EVERYWHERE => events.send(Event::DeleteEverywhere)?,
            PUT_BACK => events.send(Event::PutBack)?,
            REMOVE_HERE => events.send(Event::RemoveHere)?,
            KEEP_HERE => events.send(Event::KeepHere)?,
            SETTINGS => open_app(),
            QUIT => unsafe { DestroyWindow(self.hwnd()) }?,
            _ => {}
        }
        Ok(())
    }

    /// Do what another copy asked for. Anything else is ignored.
    fn request(self, request: usize) {
        let tray = TRAY.with_borrow(|tray| {
            tray.as_ref().map(|t| (t.shared.clone(), t.events.clone()))
        });
        let Some((shared, events)) = tray else { return };
        // Backups are told directly, since the sync can be busy for a while.
        let event = match request {
            SYNC => {
                shared.tell_backup(Message::Now);
                Event::SyncNow
            }
            PAUSE | RESUME => {
                shared.pause_backup(request == PAUSE);
                Event::SetPaused(request == PAUSE)
            }
            ACCEPT_OLDER => Event::AcceptOlderState,
            _ => return,
        };
        let _ = events.send(event);
    }

    /// Pass on a request about backups. False if it could not be taken now.
    fn backup_request(self, data: &COPYDATASTRUCT) -> bool {
        const LONGEST: usize = 32 * 1024;
        let len = data.cbData as usize / 2;
        if data.lpData.is_null() || len > LONGEST {
            return false;
        }
        // Not read as `u16`, which would need the data to be aligned.
        let bytes = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), len * 2) };
        let wide: Vec<u16> =
            bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_ne_bytes(*pair)).collect();
        let path = PathBuf::from(OsString::from_wide(&wide));
        let request = match data.dwData & 0xff {
            BACKUP_ON => Request::On(path),
            BACKUP_OFF => Request::Off(path),
            BACKUP_REMOVE => Request::Remove(path, data.dwData >> 8),
            BACKUP_KEEP => Request::Keep(path),
            _ => return false,
        };
        // Can arrive while the icon is being drawn.
        TRAY.with(|tray| {
            let Ok(tray) = tray.try_borrow() else { return false };
            tray.as_ref().is_some_and(|t| t.shared.tell_backup(Message::Request(request)))
        })
    }

    fn open_folder(self) {
        let folder = TRAY.with_borrow(|tray| tray.as_ref().and_then(|t| t.shared.get().folder));
        if let Some(folder) = folder {
            open(&folder);
        }
    }

    fn toggle_panel(self) {
        let state = TRAY.with_borrow(|tray| {
            tray.as_ref()
                .map(|t| (t.shared.clone(), t.events.clone()))
        });
        if let Some((shared, events)) = state {
            panel::toggle(self.hwnd(), shared, events);
        }
    }
}

/// Open the app's window, or bring it to the front.
fn open_app() {
    if let Ok(program) = std::env::current_exe() {
        open(&program.with_file_name("OpsDeskDrive.exe"));
    }
}

/// Open a folder or program as if it were double-clicked.
fn open(path: &Path) {
    let path = wide(path);
    let path = PCWSTR(path.as_ptr());
    unsafe { ShellExecuteW(None, w!("open"), path, None, None, SW_SHOWNORMAL) };
}

/// Ask a running copy to do something. False if there is none.
pub fn tell_running(message: RunningCopy) -> bool {
    let Ok(hwnd) = (unsafe { FindWindowW(CLASS, None) }) else {
        return false;
    };
    let (message, wparam, lparam) = match message {
        RunningCopy::Quit => (WM_CLOSE, 0, 0),
        RunningCopy::OpenFolder => (WM_TRAY, 0, WM_LBUTTONUP as isize),
        RunningCopy::SyncNow => (WM_REQUEST, SYNC, 0),
        RunningCopy::Pause => (WM_REQUEST, PAUSE, 0),
        RunningCopy::Resume => (WM_REQUEST, RESUME, 0),
        RunningCopy::AcceptOlder => (WM_REQUEST, ACCEPT_OLDER, 0),
    };
    unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), LPARAM(lparam)) }.is_ok()
}

/// Ask a running copy to change what is backed up. Whether it could is in `status.json`.
pub fn tell_backup(request: &Request) -> Result<()> {
    let (code, path) = match request {
        Request::On(path) => (BACKUP_ON, path),
        Request::Off(path) => (BACKUP_OFF, path),
        Request::Remove(path, shown) => (BACKUP_REMOVE | (shown << 8), path),
        Request::Keep(path) => (BACKUP_KEEP, path),
    };
    let hwnd = unsafe { FindWindowW(CLASS, None) }.context("syncing is not running")?;
    let mut path = wide(path);
    path.pop();
    let data = COPYDATASTRUCT {
        dwData: code,
        cbData: (path.len() * 2) as u32,
        lpData: path.as_mut_ptr().cast(),
    };
    let data = LPARAM(&raw const data as isize);
    // Refused while connecting, which does not take long.
    for _ in 0..20 {
        let mut taken = 0;
        let flags = SMTO_ABORTIFHUNG;
        unsafe {
            SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), data, flags, 5000, Some(&mut taken))
        };
        if taken == 1 {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    bail!("backups are not running");
}

pub enum RunningCopy {
    Quit,
    OpenFolder,
    SyncNow,
    Pause,
    Resume,
    /// Go on although the server shows an older copy.
    AcceptOlder,
}

unsafe extern "system" fn on_message(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let window = Window(hwnd.0 as isize);
    let taskbar_created = TRAY
        .try_with(|tray| {
            let tray = tray.try_borrow().ok()?;
            tray.as_ref().map(|t| t.taskbar_created)
        })
        .ok()
        .flatten();
    match message {
        WM_TRAY => match lparam.0 as u32 {
            WM_LBUTTONDOWN => DOUBLE_CLICK.set(false),
            // The first click has already opened the panel.
            WM_LBUTTONDBLCLK => {
                DOUBLE_CLICK.set(true);
                panel::close();
                open_app();
            }
            WM_LBUTTONUP if DOUBLE_CLICK.take() => {}
            WM_LBUTTONUP => window.toggle_panel(),
            WM_RBUTTONUP => {
                let _ = window.show_menu();
            }
            NIN_BALLOONUSERCLICK => window.open_folder(),
            _ => {}
        },
        WM_STATUS => window.refresh(),
        WM_REQUEST => window.request(wparam.0),
        WM_COPYDATA => {
            let data = unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref() };
            return LRESULT(data.is_some_and(|data| window.backup_request(data)).into());
        }
        WM_DESTROY => unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &window.icon_data());
            PostQuitMessage(0);
        },
        _ if Some(message) == taskbar_created => window.refresh(),
        // Includes WM_CLOSE, which destroys the window.
        _ => return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
    LRESULT(0)
}
