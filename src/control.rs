//! 每个 Windows 登录会话只运行一个实例。两个常驻事件均由系统在进程退出时释放。
use std::{
    env, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{self, Command, Stdio},
    ptr::null,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::{Console::*, Threading::*},
    },
    core::{PCWSTR, w},
};

const STOP: PCWSTR = w!(r"Local\WifiGuard.Stop.v1");
const OBSERVE: PCWSTR = w!(r"Local\WifiGuard.Observe.v1");
const STARTER: &str = "WIFI_GUARD_STARTER_PID";

struct Signals {
    stop: OwnedHandle,
    change: OwnedHandle,
    _observe: Option<OwnedHandle>,
}

// Windows 可在任意线程回调。句柄存活到进程退出，回调无需锁和堆分配。
static SIGNALS: OnceLock<Signals> = OnceLock::new();

fn ready_name(pid: u32) -> Vec<u16> {
    format!(r"Local\WifiGuard.Ready.{pid}")
        .encode_utf16()
        .chain([0])
        .collect()
}

// 本模块仅传入静态宽字符串、仍然存活的 ready_name 缓冲区或空指针。
fn create(name: PCWSTR, manual: bool) -> io::Result<OwnedHandle> {
    let h = unsafe { CreateEventW(null(), manual.into(), 0, name) };
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let existed = !name.is_null() && unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // CreateEventW 成功时总是返回调用者拥有的新句柄，即使对象已存在。
    let event = unsafe { OwnedHandle::from_raw_handle(h) };
    if existed {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "守护程序已在运行或正在启动",
        ));
    }
    Ok(event)
}

fn open(name: PCWSTR, access: u32) -> io::Result<Option<OwnedHandle>> {
    let h = unsafe { OpenEventW(access, 0, name) };
    if !h.is_null() {
        return Ok(Some(unsafe { OwnedHandle::from_raw_handle(h) }));
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
        Ok(None)
    } else {
        Err(e)
    }
}

fn signal(event: &OwnedHandle) -> io::Result<()> {
    if unsafe { SetEvent(event.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn running() -> io::Result<bool> {
    Ok(open(STOP, SYNCHRONIZATION_SYNCHRONIZE)?.is_some())
}

pub fn observing() -> io::Result<bool> {
    Ok(open(OBSERVE, SYNCHRONIZATION_SYNCHRONIZE)?.is_some())
}

pub fn start(args: &[String]) -> io::Result<()> {
    if running()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "守护程序已在运行",
        ));
    }
    // 独立的临时握手事件可区分并发启动。只有抢到 STOP 的子进程才会通知父进程。
    let pid = process::id();
    let ready = create(ready_name(pid).as_ptr(), true)?;
    let child = Command::new(env::current_exe()?)
        .arg("worker")
        .args(args)
        .env(STARTER, pid.to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let handles = [child.as_raw_handle(), ready.as_raw_handle()];
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, 3000) } {
        WAIT_OBJECT_0 => Err(io::Error::other(
            "后台进程在初始化时退出，请用 run 查看原因",
        )),
        1 => Ok(()),
        WAIT_TIMEOUT => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "后台启动确认超时，请用 status 查看状态",
        )),
        _ => Err(io::Error::last_os_error()),
    }
}

pub fn stop() -> io::Result<()> {
    let Some(event) = open(STOP, EVENT_MODIFY_STATE)? else {
        return Ok(());
    };
    signal(&event)?;
    drop(event); // 若继续持有句柄，命名对象即使在守护进程退出后也会存在。
    let start = Instant::now();
    while running()? {
        if start.elapsed() >= Duration::from_secs(5) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "已请求停止，等待退出超时",
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

unsafe extern "system" fn on_ctrl(code: u32) -> i32 {
    if matches!(code, CTRL_C_EVENT | CTRL_BREAK_EVENT) {
        if let Some(s) = SIGNALS.get() {
            return unsafe { SetEvent(s.stop.as_raw_handle()) };
        }
    }
    0
}

pub fn initialize(observe: bool) -> io::Result<()> {
    let signals = Signals {
        stop: create(STOP, true)?,
        change: create(null(), false)?,
        _observe: if observe {
            Some(create(OBSERVE, true)?)
        } else {
            None
        },
    };
    SIGNALS
        .set(signals)
        .map_err(|_| io::Error::other("控制事件已初始化"))?;
    if let Ok(pid) = env::var(STARTER) {
        let pid = pid
            .parse()
            .map_err(|_| io::Error::other("启动进程编号无效"))?;
        let ready = open(ready_name(pid).as_ptr(), EVENT_MODIFY_STATE)?
            .ok_or_else(|| io::Error::other("启动进程已退出"))?;
        signal(&ready)?;
    } else if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), 1) } == 0 {
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(ERROR_INVALID_HANDLE as i32) {
            return Err(e);
        }
    }
    Ok(())
}

pub fn wake() {
    if let Some(s) = SIGNALS.get() {
        unsafe {
            SetEvent(s.change.as_raw_handle());
        }
    }
}

pub fn request_stop() {
    if let Some(s) = SIGNALS.get() {
        let _ = signal(&s.stop);
    }
}

pub fn stopping() -> bool {
    SIGNALS
        .get()
        .is_some_and(|s| unsafe { WaitForSingleObject(s.stop.as_raw_handle(), 0) == WAIT_OBJECT_0 })
}

/// 停止事件优先。网络变化或超时触发复查，连续的多次变化合并为一次唤醒。
pub fn wait(seconds: u64) -> io::Result<bool> {
    let s = SIGNALS
        .get()
        .ok_or_else(|| io::Error::other("控制事件未初始化"))?;
    let handles = [s.stop.as_raw_handle(), s.change.as_raw_handle()];
    let ms = seconds.saturating_mul(1000).min(u64::from(u32::MAX - 1)) as u32;
    match unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, ms) } {
        WAIT_OBJECT_0 => Ok(false),
        1 | WAIT_TIMEOUT => Ok(true),
        _ => Err(io::Error::last_os_error()),
    }
}
