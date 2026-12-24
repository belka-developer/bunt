//! Список процессов напрямую через Windows API: раньше на каждый опрос запускался PowerShell.

/// Подходит ли имя exe под шаблон в духе Get-Process: «winws,winws2», «vc_redist*».
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn matches(exe: &str, pattern: &str) -> bool {
    let exe = exe.to_lowercase();
    let name = exe.strip_suffix(".exe").unwrap_or(&exe);
    pattern.split(',').any(|p| {
        let p = p.trim().to_lowercase();
        match p.strip_suffix('*') {
            Some(prefix) => name.starts_with(prefix),
            None => name == p,
        }
    })
}

#[cfg(windows)]
pub(crate) fn list(pattern: &str) -> Vec<(u32, String)> {
    use std::ffi::c_void;

    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> *mut c_void;
        fn Process32FirstW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: *mut c_void, entry: *mut Entry) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    const SNAPPROCESS: u32 = 0x2;
    const QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    /// Пустая строка, если Windows не отдаёт путь (например, без прав администратора).
    fn path_of(pid: u32) -> String {
        // SAFETY: дескриптор проверяется на null и закрывается; размер буфера передаётся вместе с ним
        unsafe {
            let process = OpenProcess(QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return String::new();
            }
            let mut buf = vec![0u16; 32768];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            if ok == 0 {
                String::new()
            } else {
                String::from_utf16_lossy(&buf[..len as usize])
            }
        }
    }

    let mut out = Vec::new();
    // SAFETY: структура нужного размера, снимок проверяется и закрывается
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(SNAPPROCESS, 0);
        if snapshot as isize == -1 {
            return out;
        }
        let mut entry: Entry = std::mem::zeroed();
        entry.size = std::mem::size_of::<Entry>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            let end = entry
                .exe
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.exe.len());
            if matches(&String::from_utf16_lossy(&entry.exe[..end]), pattern) {
                out.push((entry.pid, path_of(entry.pid)));
            }
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    out
}

#[cfg(not(windows))]
pub(crate) fn list(_pattern: &str) -> Vec<(u32, String)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_like_get_process() {
        assert!(matches("WinWS2.exe", "winws,winws2"));
        assert!(matches("vc_redist.x64.exe", "vc_redist*"));
        assert!(!matches("xray-helper.exe", "xray"));
    }

    #[cfg(windows)]
    #[test]
    fn finds_current_process() {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_stem().unwrap().to_string_lossy().to_string();
        let found = list(&name);
        assert!(found
            .iter()
            .any(|(id, path)| *id == std::process::id() && !path.is_empty()));
    }
}
