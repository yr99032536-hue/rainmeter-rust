use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::SystemTime;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    modified: SystemTime,
    size: u64,
}

impl FileStamp {
    pub fn read(path: &Path) -> Option<Self> {
        let file = fs::metadata(path).ok()?;
        Some(Self {
            modified: file.modified().ok()?,
            size: file.len(),
        })
    }
}

pub struct DirectoryWatch(HANDLE);

impl DirectoryWatch {
    pub fn new(folder: &Path, subtree: bool) -> Result<Self, std::io::Error> {
        let path: Vec<_> = folder.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: The buffer is NUL-terminated and the result is owned by this wrapper.
        let handle = unsafe {
            FindFirstChangeNotificationW(
                path.as_ptr(),
                i32::from(subtree),
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_SIZE,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    pub fn handle(&self) -> HANDLE {
        self.0
    }

    pub fn rearm(&self) -> bool {
        // SAFETY: The change notification remains owned by this wrapper.
        unsafe { FindNextChangeNotification(self.0) != 0 }
    }
}

impl Drop for DirectoryWatch {
    fn drop(&mut self) {
        // SAFETY: This releases the owned change notification once.
        unsafe { FindCloseChangeNotification(self.0) };
    }
}
