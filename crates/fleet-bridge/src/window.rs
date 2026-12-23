//! Shows or hides the main window of a running MT5 terminal. The terminal keeps working
//! while hidden. Only its main window is touched, so login and error dialogs stay visible.

#[cfg(windows)]
pub fn set_terminal_visible(exe_path: &str, visible: bool) -> bool {
    imp::set_visible(exe_path, visible)
}

#[cfg(not(windows))]
pub fn set_terminal_visible(_: &str, _: bool) -> bool {
    false
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    type Handle = *mut c_void;
    type EnumProc = unsafe extern "system" fn(Handle, isize) -> i32;

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(cb: EnumProc, param: isize) -> i32;
        fn GetClassNameW(w: Handle, buf: *mut u16, len: i32) -> i32;
        fn GetWindowThreadProcessId(w: Handle, pid: *mut u32) -> u32;
        fn ShowWindowAsync(w: Handle, cmd: i32) -> i32;
        fn IsIconic(w: Handle) -> i32;
        fn SetForegroundWindow(w: Handle) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(p: Handle, flags: u32, buf: *mut u16, len: *mut u32) -> i32;
        fn CloseHandle(h: Handle) -> i32;
    }

    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;
    const SW_RESTORE: i32 = 9;

    struct Search {
        exe: String,
        found: Vec<Handle>,
    }

    fn exe_of(window: Handle) -> Option<String> {
        let mut pid = 0;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: every pointer is to a live local; the process handle is closed below.
        let ok = unsafe {
            GetWindowThreadProcessId(window, &mut pid);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            ok
        };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }

    unsafe extern "system" fn visit(window: Handle, param: isize) -> i32 {
        // SAFETY: `param` is the `Search` that outlives the EnumWindows call.
        let search = unsafe { &mut *(param as *mut Search) };
        let mut buf = [0u16; 128];
        // SAFETY: the buffer is live and its length is passed along.
        let n = unsafe { GetClassNameW(window, buf.as_mut_ptr(), buf.len() as i32) };
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if class.starts_with("MetaQuotes::MetaTrader::")
            && exe_of(window).is_some_and(|e| fleet_core::account_key(&e) == search.exe)
        {
            search.found.push(window);
        }
        1
    }

    pub fn set_visible(exe_path: &str, visible: bool) -> bool {
        let mut search = Search {
            exe: fleet_core::account_key(exe_path),
            found: Vec::new(),
        };
        // SAFETY: `visit` only runs during this call; the handles are plain values and
        // the API tolerates windows that are gone. The async call cannot block on MT5.
        unsafe {
            EnumWindows(visit, &mut search as *mut Search as isize);
            for w in &search.found {
                if visible {
                    let cmd = if IsIconic(*w) != 0 {
                        SW_RESTORE
                    } else {
                        SW_SHOW
                    };
                    ShowWindowAsync(*w, cmd);
                    SetForegroundWindow(*w);
                } else {
                    ShowWindowAsync(*w, SW_HIDE);
                }
            }
        }
        !search.found.is_empty()
    }
}
