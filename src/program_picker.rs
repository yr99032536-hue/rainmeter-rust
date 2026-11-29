use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::GdiPlus::{
    GdipCreateBitmapFromHICON, GdipDisposeImage, GdipSaveImageToFile, GpBitmap, Ok as GDIP_OK,
};
use windows_sys::Win32::UI::Controls::Dialogs::{
    CommDlgExtendedError, GetOpenFileNameW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
use windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon;
use windows_sys::core::{GUID, w};

pub(crate) fn pick(window: HWND) -> Result<Option<PathBuf>, String> {
    let programs = std::env::var_os("PROGRAMDATA")
        .map(|path| Path::new(&path).join(r"Microsoft\Windows\Start Menu\Programs"));
    let directory = programs
        .as_deref()
        .map(Path::as_os_str)
        .map(wide)
        .transpose()?;
    let mut selected = vec![0; 32_768];
    // SAFETY: The dialog borrows our filter, output buffer and optional directory until it returns.
    unsafe {
        let mut dialog: OPENFILENAMEW = std::mem::zeroed();
        dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        dialog.hwndOwner = window;
        dialog.lpstrFilter = w!("Programs and shortcuts (*.exe; *.lnk)\0*.exe;*.lnk\0");
        dialog.nFilterIndex = 1;
        dialog.lpstrFile = selected.as_mut_ptr();
        dialog.nMaxFile = selected.len() as u32;
        dialog.lpstrInitialDir = directory.as_ref().map_or(null(), |value| value.as_ptr());
        dialog.lpstrTitle = w!("Select a program or shortcut");
        dialog.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if GetOpenFileNameW(&mut dialog) == 0 {
            let error = CommDlgExtendedError();
            return if error == 0 {
                Ok(None)
            } else {
                Err(format!("The program picker failed ({error})"))
            };
        }
    }
    let end = selected
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(selected.len());
    let path = PathBuf::from(OsString::from_wide(&selected[..end]));
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("lnk"))
    {
        return Err("Choose an EXE program or LNK shortcut".into());
    }
    Ok(Some(path))
}

pub(crate) fn save_icon(program: &Path, destination_png: &Path) -> Result<(), String> {
    crate::image::start_gdiplus()?;
    let program = wide(program.as_os_str())?;
    let destination = wide(destination_png.as_os_str())?;
    // CLSID of Windows GDI+'s built-in PNG encoder.
    const PNG: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    // SAFETY: Windows borrows both terminated paths. SHGFI_ICON returns an owned HICON.
    // GdipCreateBitmapFromHICON copies the icon pixels and returns an owned bitmap.
    unsafe {
        let mut file: SHFILEINFOW = std::mem::zeroed();
        if SHGetFileInfoW(
            program.as_ptr(),
            0,
            &mut file,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        ) == 0
            || file.hIcon.is_null()
        {
            return Err("Windows could not extract this program icon".into());
        }
        let mut bitmap: *mut GpBitmap = null_mut();
        let status = GdipCreateBitmapFromHICON(file.hIcon, &mut bitmap);
        DestroyIcon(file.hIcon);
        if status != GDIP_OK || bitmap.is_null() {
            return Err(format!(
                "GDI+ could not convert the program icon ({status})"
            ));
        }
        let status = GdipSaveImageToFile(bitmap.cast(), destination.as_ptr(), &PNG, null());
        GdipDisposeImage(bitmap.cast());
        if status != GDIP_OK {
            return Err(format!("GDI+ could not save the PNG icon ({status})"));
        }
    }
    Ok(())
}

fn wide(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut units: Vec<_> = value.encode_wide().collect();
    if units.contains(&0) {
        return Err("The file path contains an embedded NUL".into());
    }
    units.push(0);
    Ok(units)
}
