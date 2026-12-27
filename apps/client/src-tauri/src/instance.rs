//! Profile-scoped single-instance guard for the Windows client.
//!
//! `tauri-plugin-single-instance` keys its named mutex on the Tauri app
//! identifier only, so every `--profile` would collide: the second development
//! client (`dev-two-clients.ps1`) could never open, while a repeated launch of
//! the *same* profile was still able to race a wedged first instance into a
//! second WebView2 user-data folder. This module owns the lock instead:
//!
//! * the mutex name is derived from the resolved profile directory, so two
//!   profiles run side by side and one profile has exactly one process;
//! * the first instance publishes a hidden message-only-style window on its own
//!   thread (not the tao event loop), so it answers even while the UI thread is
//!   still starting the engine;
//! * the second instance forwards its argv (`svyaz-node://...`) and exits
//!   *before* Tauri creates a WebView2 environment, so a duplicate can never
//!   touch the profile's SQLite or WebView2 cache;
//! * if the owner does not answer within two seconds it is wedged: the second
//!   instance shows a native error instead of starting a broken second window.
//!
//! The module is Windows-only; other desktops keep their previous behaviour
//! (no single-instance guard at all).

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::ptr;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    FindWindowW, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, MessageBoxW,
    RegisterClassExW, SendMessageTimeoutW, SetWindowLongPtrW, TranslateMessage, CREATESTRUCTW,
    GWLP_USERDATA, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MSG, SMTO_ABORTIFHUNG, SMTO_BLOCK,
    WM_COPYDATA, WM_CREATE, WM_DESTROY, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

/// How long the second instance waits for the owner window to appear.
const WINDOW_WAIT_STEPS: usize = 80;
const WINDOW_WAIT_STEP: Duration = Duration::from_millis(25);
/// Hard deadline for the owner to consume the forwarded argv. A wedged event
/// loop must be reported instead of retried forever.
const FORWARD_TIMEOUT_MS: u32 = 2_000;
/// `COPYDATASTRUCT.dwData` marker for the NUL-separated payload.
const COPYDATA_MARKER: usize = 0x5359_5a01;

/// Result of the startup handshake.
pub enum Acquire {
    /// This process owns the profile; the guard must live for the whole run.
    Owner(InstanceGuard),
    /// Another healthy process owns the profile and its UI accepted our argv.
    Forwarded,
    /// Another process owns the mutex but its UI did not answer within the
    /// deadline — it is wedged, and starting a second engine would corrupt the
    /// profile instead of helping the user.
    Unresponsive,
}

/// Owns the named mutex for the lifetime of the process. The OS releases it on
/// exit, including `std::process::exit`, so the guard only has to stay alive.
pub struct InstanceGuard {
    mutex: isize,
}

// The handle is just a kernel object; Tauri keeps it in managed state.
unsafe impl Send for InstanceGuard {}
unsafe impl Sync for InstanceGuard {}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if self.mutex != 0 {
            unsafe {
                CloseHandle(self.mutex as _);
            }
        }
    }
}

/// Stable, case-insensitive key for one profile directory.
///
/// A path hash (instead of the profile name) keeps two installs that point at
/// different profile roots apart and survives a renamed profile directory.
pub fn profile_key(profile_dir: &Path) -> String {
    let mut normalized = profile_dir.to_string_lossy().replace('/', "\\");
    normalized.make_ascii_lowercase();
    while normalized.len() > 1 && normalized.ends_with('\\') {
        normalized.pop();
    }
    // FNV-1a 64 is stable across runs and Rust versions, unlike DefaultHasher.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("SvyazNode-{hash:016x}")
}

/// Try to become the one process for `key`.
///
/// `forward` runs on the receiver thread of the owner and reports whether the
/// UI actually took the argv (it queues the work on the main thread and waits).
/// Returning `false` makes the second instance report a wedged owner instead of
/// pretending it handed the link over.
pub fn acquire<F>(key: &str, forward: F) -> Acquire
where
    F: Fn(Vec<String>) -> bool + Send + 'static,
{
    let Some(guard) = lock(key) else {
        return forward_to_owner(key);
    };
    spawn_target_thread(key.to_owned(), Box::new(forward));
    Acquire::Owner(guard)
}

/// Take the profile mutex. `None` means another process already owns it.
fn lock(key: &str) -> Option<InstanceGuard> {
    let name = wide(&format!("Local\\{key}-sim"));
    let handle = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        // A valid name can only fail on resource exhaustion. Running without the
        // guard is still better than refusing to start at all.
        tracing::error!("single instance: CreateMutexW failed ({})", unsafe {
            GetLastError()
        });
        return Some(InstanceGuard { mutex: 0 });
    }
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            CloseHandle(handle as _);
        }
        return None;
    }
    Some(InstanceGuard {
        mutex: handle as isize,
    })
}

/// Hand argv to the running instance. Returns `Unresponsive` when it owns the
/// lock but its message pump does not answer within [`FORWARD_TIMEOUT_MS`].
fn forward_to_owner(key: &str) -> Acquire {
    let class = wide(&format!("{key}-sic"));
    let title = wide(&format!("{key}-siw"));
    let mut hwnd: HWND = ptr::null_mut();
    for _ in 0..WINDOW_WAIT_STEPS {
        hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
        if !hwnd.is_null() {
            break;
        }
        std::thread::sleep(WINDOW_WAIT_STEP);
    }
    if hwnd.is_null() {
        // The owner holds the mutex but never published its window (failed start
        // or a dying process). Never start a second engine: report it instead.
        tracing::warn!(
            "single instance: owner window not found within {} ms",
            WINDOW_WAIT_STEPS as u64 * WINDOW_WAIT_STEP.as_millis() as u64
        );
        return Acquire::Unresponsive;
    }

    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 {
            // Let the owner raise its own window once it reads the arguments.
            AllowSetForegroundWindow(pid);
        }
    }

    let mut data = std::env::current_dir()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    for arg in std::env::args_os() {
        data.push('\0');
        data.push_str(&arg.to_string_lossy());
    }
    let bytes = data.as_bytes();
    let cds = COPYDATASTRUCT {
        dwData: COPYDATA_MARKER,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr() as *mut _,
    };
    if send_copy_data(hwnd, &cds) {
        Acquire::Forwarded
    } else {
        // Either the receiver thread did not answer inside the deadline, or it
        // answered that the owner's UI never picked the request up.
        Acquire::Unresponsive
    }
}

/// Deliver one payload and report whether the receiver handled it (Win32 requires
/// `WM_COPYDATA` to answer non-zero on success).
fn send_copy_data(hwnd: HWND, cds: &COPYDATASTRUCT) -> bool {
    let mut result: usize = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            0,
            cds as *const _ as LPARAM,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            FORWARD_TIMEOUT_MS,
            &mut result,
        )
    };
    sent != 0 && result != 0
}

/// Native error for a wedged first instance. No WebView2 is created, so the
/// profile stays intact for the next, clean start.
pub fn report_unresponsive(profile: &str) {
    let text = crate::language::localized!("Profile “{profile}” is already running but the window is not responding.\n\nEnd the unresponsive svyaz-node.exe process in Task Manager and restart Svyaz.", profile
    );
    let text = wide(&text);
    let caption = wide(crate::language::text("Svyaz is already running"));
    unsafe {
        MessageBoxW(
            ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}

struct ForwardCtx {
    handler: Box<dyn Fn(Vec<String>) -> bool + Send>,
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

/// Publish the argv receiver on its own thread, with its own message pump. The
/// tao event loop is busy starting the engine and must not gate liveness.
fn spawn_target_thread(key: String, handler: Box<dyn Fn(Vec<String>) -> bool + Send>) {
    let spawned = std::thread::Builder::new()
        .name("single-instance".into())
        .spawn(move || unsafe {
            let class = wide(&format!("{key}-sic"));
            let title = wide(&format!("{key}-siw"));
            let instance = GetModuleHandleW(ptr::null());
            let window_class = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: 0,
                lpfnWndProc: Some(window_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: ptr::null_mut(),
                hCursor: ptr::null_mut(),
                hbrBackground: ptr::null_mut(),
                lpszMenuName: ptr::null(),
                lpszClassName: class.as_ptr(),
                hIconSm: ptr::null_mut(),
            };
            if RegisterClassExW(&window_class) == 0 {
                tracing::warn!("single instance: RegisterClassExW failed");
                return;
            }
            let ctx = Box::into_raw(Box::new(ForwardCtx { handler }));
            let hwnd = CreateWindowExW(
                // Never visible, never in the taskbar, never activatable.
                WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW,
                class.as_ptr(),
                title.as_ptr(),
                // A hidden zero-size popup is still a top-level window, which is
                // what `FindWindowW` looks at (message-only windows are skipped).
                WS_POPUP,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ctx as *const _,
            );
            if hwnd.is_null() {
                tracing::warn!("single instance: CreateWindowExW failed");
                drop(Box::from_raw(ctx));
                return;
            }

            let mut message: MSG = std::mem::zeroed();
            while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            let _ = DestroyWindow(hwnd);
        });
    if spawned.is_err() {
        tracing::warn!("single instance: receiver thread could not start");
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let create = unsafe { &*(lparam as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            0
        }
        WM_COPYDATA => {
            let copy = unsafe { &*(lparam as *const COPYDATASTRUCT) };
            if copy.dwData != COPYDATA_MARKER {
                return 1;
            }
            let bytes = if copy.lpData.is_null() || copy.cbData == 0 {
                &[][..]
            } else {
                unsafe {
                    std::slice::from_raw_parts(copy.lpData as *const u8, copy.cbData as usize)
                }
            };
            let data = String::from_utf8_lossy(bytes);
            let mut parts = data.split('\0');
            // First field is the sender's cwd, every following field is argv.
            let _cwd = parts.next();
            let args: Vec<String> = parts.map(str::to_owned).collect();
            let ctx = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ForwardCtx;
            if ctx.is_null() {
                return 0;
            }
            // A panic must never unwind through the Win32 message frame.
            let accepted =
                std::panic::catch_unwind(AssertUnwindSafe(|| unsafe { ((*ctx).handler)(args) }))
                    .unwrap_or(false);
            // 0 tells the second process “the UI did not take it”: it shows an
            // error instead of leaving the user with nothing on screen.
            u32::from(accepted) as LRESULT
        }
        WM_DESTROY => {
            let ctx = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut ForwardCtx;
            if !ctx.is_null() {
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(ctx));
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Unique name per test run so a running client never interferes.
    fn test_key(tag: &str) -> String {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        format!(
            "SvyazNodeTest-{}-{tag}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    #[test]
    fn profile_key_is_stable_and_case_insensitive() {
        let dir = PathBuf::from(r"C:\Users\alice\AppData\Local\svyaz-node\profiles\work");
        let other_case = PathBuf::from(r"c:\users\ALICE\appdata\local\svyaz-node\profiles\work\");
        assert_eq!(profile_key(&dir), profile_key(&other_case));
    }

    #[test]
    fn different_profiles_get_different_keys() {
        let alice = PathBuf::from(r"C:\profiles\alice");
        let bob = PathBuf::from(r"C:\profiles\bob");
        assert_ne!(profile_key(&alice), profile_key(&bob));
    }

    #[test]
    fn one_profile_blocks_a_duplicate_process() {
        let key = test_key("duplicate");
        let first = lock(&key);
        assert!(first.is_some(), "the first owner must get the mutex");
        assert!(
            lock(&key).is_none(),
            "a second launch on the same profile must be refused"
        );
        drop(first);
        assert!(
            lock(&key).is_some(),
            "after the owner exits the profile is free again"
        );
    }

    #[test]
    fn two_profiles_lock_concurrently() {
        let alice = lock(&test_key("alice"));
        let bob = lock(&test_key("bob"));
        assert!(alice.is_some());
        assert!(bob.is_some());
    }

    fn payload(cwd: &str, args: &[&str]) -> String {
        let mut data = cwd.to_owned();
        for arg in args {
            data.push('\0');
            data.push_str(arg);
        }
        data
    }

    /// The owner publishes a window that a second process can find, and the
    /// forwarded argv reaches the handler intact.
    #[test]
    fn forwarded_argv_reaches_the_owner() {
        let key = test_key("forward");
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_target_thread(
            key.clone(),
            Box::new(move |args| {
                let _ = tx.send(args);
                true
            }),
        );
        let hwnd = find_test_window(&key).expect("owner window must be published");

        let data = payload(r"C:\work", &[r"svyaz-node.exe", "svyaz-node://invite/ABCD"]);
        let bytes = data.as_bytes();
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_MARKER,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut _,
        };
        assert!(send_copy_data(hwnd, &cds), "a live owner must acknowledge");

        let args = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the handler must receive the forwarded argv");
        assert_eq!(args, vec!["svyaz-node.exe", "svyaz-node://invite/ABCD"]);
    }

    /// A handler that never accepts (wedged UI) is reported instead of silently
    /// pretending the link was delivered.
    #[test]
    fn a_refused_payload_is_reported() {
        let key = test_key("refuse");
        spawn_target_thread(key.clone(), Box::new(|_| false));
        let hwnd = find_test_window(&key).expect("owner window must be published");

        let data = payload(r"C:\work", &["svyaz-node://invite/ABCD"]);
        let bytes = data.as_bytes();
        let cds = COPYDATASTRUCT {
            dwData: COPYDATA_MARKER,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut _,
        };
        assert!(!send_copy_data(hwnd, &cds));
        // A payload with a foreign marker must be ignored, not accepted.
        let foreign = COPYDATASTRUCT {
            dwData: 0,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut _,
        };
        assert!(send_copy_data(hwnd, &foreign), "the window still answers");
    }

    fn find_test_window(key: &str) -> Option<HWND> {
        let class = wide(&format!("{key}-sic"));
        let title = wide(&format!("{key}-siw"));
        for _ in 0..WINDOW_WAIT_STEPS {
            let hwnd = unsafe { FindWindowW(class.as_ptr(), title.as_ptr()) };
            if !hwnd.is_null() {
                return Some(hwnd);
            }
            std::thread::sleep(WINDOW_WAIT_STEP);
        }
        None
    }
}
