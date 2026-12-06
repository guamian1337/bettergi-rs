use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
    SIGDN_FILESYSPATH, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, PWSTR, w};

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, String> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr.0 == windows::Win32::Foundation::RPC_E_CHANGED_MODE.0 {
            Ok(Self { uninit: false })
        } else {
            Err(format!("初始化 COM 失败: {hr:?}"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn path_to_wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn shell_item_to_path(item: &IShellItem) -> Result<PathBuf, String> {
    let raw: PWSTR = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }
        .map_err(|e| format!("读取选中路径失败: {e}"))?;
    let path = unsafe {
        let mut len = 0usize;
        while *raw.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(raw.0, len);
        let os = OsString::from_wide(slice);
        CoTaskMemFree(Some(raw.0 as *const _));
        PathBuf::from(os)
    };
    Ok(path)
}

fn set_initial_folder(dialog: &IFileOpenDialog, initial_dir: Option<&Path>) {
    let Some(dir) = initial_dir.filter(|p| p.is_dir()) else {
        return;
    };
    let wide = path_to_wide(dir);
    if let Ok(folder) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None) }
    {
        unsafe {
            let _ = dialog.SetFolder(&folder);
        }
    }
}

/// Opens a native Windows folder selection dialog (`IFileOpenDialog` + `FOS_PICKFOLDERS`).
pub fn pick_folder(title: &str, initial_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("创建系统文件夹选择框失败: {e}"))?;

    let title_w = to_wide(title);
    unsafe {
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let opts = dialog.GetOptions().unwrap_or_default();
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .map_err(|e| format!("配置文件夹选择框失败: {e}"))?;
    }
    set_initial_folder(&dialog, initial_dir);

    match unsafe { dialog.Show(None) } {
        Ok(()) => {
            let item = unsafe { dialog.GetResult() }
                .map_err(|e| format!("获取所选文件夹失败: {e}"))?;
            shell_item_to_path(&item).map(Some)
        }
        Err(e) if e.code() == ERROR_CANCELLED.into() => Ok(None),
        Err(e) => Err(format!("打开文件夹选择框失败: {e}")),
    }
}

/// Opens a native Windows multi-file picker for `.json` pathing scripts.
pub fn pick_json_files(title: &str, initial_dir: Option<&Path>) -> Result<Vec<PathBuf>, String> {
    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("创建系统文件选择框失败: {e}"))?;

    let title_w = to_wide(title);
    let filter_name = w!("地图追踪路线 (*.json)");
    let filter_spec = w!("*.json");
    let specs = [COMDLG_FILTERSPEC {
        pszName: filter_name,
        pszSpec: filter_spec,
    }];
    unsafe {
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let _ = dialog.SetFileTypes(&specs);
        let opts = dialog.GetOptions().unwrap_or_default();
        dialog
            .SetOptions(opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .map_err(|e| format!("配置文件选择框失败: {e}"))?;
    }
    set_initial_folder(&dialog, initial_dir);

    match unsafe { dialog.Show(None) } {
        Ok(()) => {
            let results = unsafe { dialog.GetResults() }
                .map_err(|e| format!("获取所选文件列表失败: {e}"))?;
            let count = unsafe { results.GetCount() }
                .map_err(|e| format!("读取选中文件数量失败: {e}"))?;
            let mut out = Vec::with_capacity(count as usize);
            for idx in 0..count {
                if let Ok(item) = unsafe { results.GetItemAt(idx) }
                    && let Ok(path) = shell_item_to_path(&item)
                {
                    out.push(path);
                }
            }
            Ok(out)
        }
        Err(e) if e.code() == ERROR_CANCELLED.into() => Ok(Vec::new()),
        Err(e) => Err(format!("打开文件选择框失败: {e}")),
    }
}

/// Opens a directory in Windows Explorer (creating it if needed).
pub fn open_dir_in_explorer(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("创建目录失败 ({}): {e}", dir.display()))?;
    let wide = path_to_wide(dir);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if (result.0 as isize) <= 32 {
        return Err(format!(
            "打开资源管理器失败 ({}): code={}",
            dir.display(),
            result.0 as isize
        ));
    }
    Ok(())
}

/// Opens a native Windows file picker for `.zip` script repository archives.
pub fn pick_zip_file(title: &str, initial_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("创建系统文件选择框失败: {e}"))?;

    let title_w = to_wide(title);
    let filter_name = w!("脚本仓库压缩包 (*.zip)");
    let filter_spec = w!("*.zip");
    let specs = [COMDLG_FILTERSPEC {
        pszName: filter_name,
        pszSpec: filter_spec,
    }];
    unsafe {
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let _ = dialog.SetFileTypes(&specs);
        let opts = dialog.GetOptions().unwrap_or_default();
        dialog
            .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .map_err(|e| format!("配置文件选择框失败: {e}"))?;
    }
    set_initial_folder(&dialog, initial_dir);

    match unsafe { dialog.Show(None) } {
        Ok(()) => {
            let item = unsafe { dialog.GetResult() }
                .map_err(|e| format!("获取所选文件失败: {e}"))?;
            shell_item_to_path(&item).map(Some)
        }
        Err(e) if e.code() == ERROR_CANCELLED.into() => Ok(None),
        Err(e) => Err(format!("打开文件选择框失败: {e}")),
    }
}

/// Opens a native Windows file picker for `.exe` game executables.
pub fn pick_exe_file(title: &str, initial_dir: Option<&Path>) -> Result<Option<PathBuf>, String> {
    let _com = ComGuard::init()?;
    let dialog: IFileOpenDialog =
        unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) }
            .map_err(|e| format!("创建系统文件选择框失败: {e}"))?;

    let title_w = to_wide(title);
    let filter_name = w!("原神可执行文件 (*.exe)");
    let filter_spec = w!("*.exe");
    let specs = [COMDLG_FILTERSPEC {
        pszName: filter_name,
        pszSpec: filter_spec,
    }];
    unsafe {
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        let _ = dialog.SetFileTypes(&specs);
        let opts = dialog.GetOptions().unwrap_or_default();
        dialog
            .SetOptions(opts | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)
            .map_err(|e| format!("配置文件选择框失败: {e}"))?;
    }
    set_initial_folder(&dialog, initial_dir);

    match unsafe { dialog.Show(None) } {
        Ok(()) => {
            let item = unsafe { dialog.GetResult() }
                .map_err(|e| format!("获取所选文件失败: {e}"))?;
            shell_item_to_path(&item).map(Some)
        }
        Err(e) if e.code() == ERROR_CANCELLED.into() => Ok(None),
        Err(e) => Err(format!("打开文件选择框失败: {e}")),
    }
}
