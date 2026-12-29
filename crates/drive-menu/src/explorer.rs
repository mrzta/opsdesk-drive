//! The COM side: a class for each entry, which File Explorer asks for its text and state.

use std::{ffi::c_void, path::PathBuf, process::Command};

use windows::{
    core::{implement, w, Interface, Ref, BOOL, GUID, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER,
            HMODULE, MAX_PATH, S_FALSE, S_OK,
        },
        System::{
            Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl},
            LibraryLoader::{
                GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            },
            SystemServices::{SFGAO_FOLDER, SFGAO_STREAM},
        },
        UI::Shell::{
            IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItem,
            IShellItemArray, SHStrDupW, ECF_DEFAULT, ECS_ENABLED, ECS_HIDDEN, SIGDN_FILESYSPATH,
        },
    },
};

use crate::place::{folders, is_inside};

/// The same ids as in the manifest.
const COPY: GUID = GUID::from_u128(0x841424c1_9a40_4c58_97cc_3f1fb01af9dc);
const OPEN: GUID = GUID::from_u128(0x5bec8588_b0c1_4d8b_b4c0_00ca8b07de79);
const VERSIONS: GUID = GUID::from_u128(0xd443783f_8a44_4965_8ce6_9ee08ca238ce);

#[derive(Clone, Copy)]
struct Entry {
    id: GUID,
    title: PCWSTR,
    command: &'static str,
    files_only: bool,
}

fn entry(id: &GUID) -> Option<Entry> {
    let (title, command, files_only) = match *id {
        COPY => (w!("Copy share link"), "copy-share-link", true),
        OPEN => (w!("Open in OpsDesk Drive"), "open-in-app", false),
        VERSIONS => (w!("Version history"), "version-history", true),
        _ => return None,
    };
    Some(Entry { id: *id, title, command, files_only })
}

#[implement(IExplorerCommand)]
struct MenuEntry(Entry);

impl MenuEntry {
    /// The selected item, if this entry is for it.
    fn target(&self, items: Ref<IShellItemArray>) -> Option<PathBuf> {
        let items = items.as_ref()?;
        // Each item would start its own copy, and only the last result would survive.
        if unsafe { items.GetCount() }.ok()? != 1 {
            return None;
        }
        let item = unsafe { items.GetItemAt(0) }.ok()?;
        if self.0.files_only && is_folder(&item) {
            return None;
        }
        let path = file_path(&item)?;
        let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        let json = std::fs::read(local.join("OpsDeskDrive").join("folders.json")).ok()?;
        folders(&json)
            .iter()
            .any(|root| is_inside(root, &path))
            .then(|| path.into())
    }
}

fn is_folder(item: &IShellItem) -> bool {
    // A zip file is both a folder and a stream.
    unsafe { item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM) }
        .is_ok_and(|found| found & (SFGAO_FOLDER | SFGAO_STREAM) == SFGAO_FOLDER)
}

fn file_path(item: &IShellItem) -> Option<String> {
    unsafe {
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = name.to_string().ok();
        CoTaskMemFree(Some(name.0 as *const c_void));
        path
    }
}

/// A program beside this library.
fn program(name: &str) -> windows::core::Result<PathBuf> {
    let mut module = HMODULE::default();
    let mut buffer = [0u16; MAX_PATH as usize * 4];
    let length = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(entry as *const () as *const u16),
            &mut module,
        )?;
        GetModuleFileNameW(Some(module), &mut buffer)
    };
    let library = PathBuf::from(String::from_utf16_lossy(&buffer[..length as usize]));
    Ok(library.with_file_name(name))
}

impl IExplorerCommand_Impl for MenuEntry_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        unsafe { SHStrDupW(self.0.title) }
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        let icon = format!("{},0\0", program("OpsDeskDrive.exe")?.display());
        let icon: Vec<u16> = icon.encode_utf16().collect();
        unsafe { SHStrDupW(PCWSTR(icon.as_ptr())) }
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> windows::core::Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> windows::core::Result<GUID> {
        Ok(self.0.id)
    }

    fn GetState(&self, items: Ref<IShellItemArray>, _slow: BOOL) -> windows::core::Result<u32> {
        let state = if self.target(items).is_some() { ECS_ENABLED } else { ECS_HIDDEN };
        Ok(state.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _context: Ref<IBindCtx>) -> windows::core::Result<()> {
        let Some(path) = self.target(items) else {
            return Ok(());
        };
        Command::new(program("OpsDeskDriveSync.exe")?)
            .arg(self.0.command)
            .arg(path)
            .spawn()
            .map(drop)
            .map_err(|_| E_FAIL.into())
    }

    fn GetFlags(&self) -> windows::core::Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> windows::core::Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

#[implement(IClassFactory)]
struct Factory(Entry);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<windows::core::IUnknown>,
        interface: *const GUID,
        object: *mut *mut c_void,
    ) -> windows::core::Result<()> {
        if object.is_null() || interface.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *object = std::ptr::null_mut() };
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExplorerCommand = MenuEntry(self.0).into();
        unsafe { command.query(interface, object) }.ok()
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// # Safety
/// Called by COM, with pointers that are valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    class: *const GUID,
    interface: *const GUID,
    object: *mut *mut c_void,
) -> HRESULT {
    if class.is_null() || interface.is_null() || object.is_null() {
        return E_POINTER;
    }
    unsafe { *object = std::ptr::null_mut() };
    let Some(entry) = entry(unsafe { &*class }) else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    let factory: IClassFactory = Factory(entry).into();
    let result = unsafe { factory.query(interface, object) };
    if result.is_ok() { S_OK } else { result }
}

/// It stays loaded until its host process ends, which Windows does soon after the menu closes.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}
