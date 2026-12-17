//! 手动检查独立于托盘状态变更。同样的结果也必须回应每一次点击。
use crate::{
    control, guard,
    tray::{self, Icon},
    wlan::Id,
};
use std::{
    cell::Cell,
    io,
    mem::size_of,
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, SYSTEMTIME, WPARAM},
        Graphics::Gdi::{
            COLOR_WINDOW, COLOR_WINDOWTEXT, CreateFontIndirectW, DeleteObject, FW_BOLD, GetObjectW,
            GetSysColor, GetSysColorBrush, LOGFONTW, SetBkColor, SetTextColor,
        },
        System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetLocalTime},
        UI::{
            Controls::ShowScrollBar, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*,
        },
    },
    core::PCWSTR,
};

const TEMPLATE: PCWSTR = 202usize as PCWSTR;
const ICON: i32 = 220;
const TITLE: i32 = 221;
const TIME: i32 = 222;
const BODY: i32 = 223;
const TEST: i32 = 224;
const REAL: i32 = 243;
const SIMULATE: i32 = 246;
const TARGET: i32 = 241;
thread_local! {static WINDOW:Cell<HWND>=const{Cell::new(null_mut())};}
const RECEIVED: u32 = WM_APP + 42;
const TIMEOUT: usize = 12;

pub struct Report {
    pub icon: Icon,
    pub title: &'static str,
    pub body: String,
}

impl Report {
    pub fn failure(body: String) -> Self {
        Self {
            icon: Icon::Retry,
            title: "本次检查未完成",
            body,
        }
    }
}

struct Mailbox {
    hwnd: usize,
    serial: usize,
    target: Option<Id>,
    available: Vec<(Id, String)>,
    reply: Option<(Report, bool)>,
}

static BOX: Mutex<Mailbox> = Mutex::new(Mailbox {
    hwnd: 0,
    serial: 0,
    target: None,
    available: Vec::new(),
    reply: None,
});
static PENDING: AtomicUsize = AtomicUsize::new(0);

/// 在读取新一轮接口信息前取走请求，避免正在进行的旧检查覆盖更新的结果。
pub fn take() -> Option<usize> {
    match PENDING.swap(0, Ordering::AcqRel) {
        0 => None,
        n => Some(n),
    }
}

pub fn set_targets(serial: usize, available: Vec<(Id, String)>) {
    let mut m = BOX.lock().unwrap();
    if m.hwnd != 0 && m.serial == serial {
        m.available = available;
    }
}
pub fn target(serial: usize) -> Option<Id> {
    let m = BOX.lock().unwrap();
    if m.hwnd != 0 && m.serial == serial {
        m.target
    } else {
        None
    }
}
pub fn active(serial: usize) -> bool {
    let m = BOX.lock().unwrap();
    m.hwnd != 0 && m.serial == serial
}
pub fn finish(serial: usize, report: Report) {
    publish(serial, report, true);
}
pub fn progress(serial: usize, report: Report) {
    publish(serial, report, false);
}
fn publish(serial: usize, report: Report, done: bool) {
    let mut m = BOX.lock().unwrap();
    if m.serial != serial || m.hwnd == 0 {
        return;
    }
    m.reply = Some((report, done));
    let hwnd = m.hwnd;
    drop(m);
    // 只跨线程投递序号，报告仍由互斥锁保护，不传递悬空指针。
    unsafe {
        PostMessageW(hwnd as HWND, RECEIVED, serial, 0);
    }
}

fn text(hwnd: HWND, id: i32, value: &str) {
    let buf: Vec<_> = value.encode_utf16().chain([0]).collect();
    unsafe {
        SetDlgItemTextW(hwnd, id, buf.as_ptr());
    }
}

fn display(hwnd: HWND, report: &Report, stamp: &str) {
    // LoadIconW 返回由系统管理的共享句柄。
    unsafe {
        let icon = LoadIconW(GetModuleHandleW(null_mut()), report.icon as usize as PCWSTR);
        SendDlgItemMessageW(hwnd, ICON, STM_SETICON, icon as usize, 0);
    }
    text(hwnd, TITLE, report.title);
    text(hwnd, TIME, stamp);
    unsafe {
        let edit = GetDlgItem(hwnd, BODY);
        ShowScrollBar(edit, SB_VERT, 1);
        text(hwnd, BODY, &report.body);
        let mut info = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE,
            ..Default::default()
        };
        if GetScrollInfo(edit, SB_VERT, &mut info) != 0
            && info.nPage > 0
            && info.nMax - info.nMin < info.nPage as i32
        {
            ShowScrollBar(edit, SB_VERT, 0);
        }
    }
}

fn begin(hwnd: HWND, target: Option<Id>) {
    let mut m = BOX.lock().unwrap();
    m.serial = m.serial.wrapping_add(1).max(1);
    m.target = target;
    m.hwnd = hwnd as usize;
    m.reply = None;
    let seq = m.serial;
    drop(m);
    display(
        hwnd,
        &Report {
            icon: Icon::App,
            title: if target.is_some() {
                "正在准备重连测试…"
            } else {
                "正在检查 Wi-Fi…"
            },
            body: "正在读取无线网卡和 Windows 联网状态。".into(),
        },
        "",
    );
    unsafe {
        EnableWindow(GetDlgItem(hwnd, TEST), 0);
        SetTimer(
            hwnd,
            TIMEOUT,
            if target.is_some() { 55_000 } else { 10_000 },
            None,
        );
    }
    PENDING.store(seq, Ordering::Release);
    control::wake();
}

fn consume(hwnd: HWND, serial: Option<usize>) {
    let mut m = BOX.lock().unwrap();
    if m.hwnd != hwnd as usize || serial.is_some_and(|s| s != m.serial) {
        return;
    }
    let (report, done) = match m.reply.take() {
        Some(result) if serial.is_some() || result.1 => result,
        _ if serial.is_none() => (
            Report::failure("Windows 无线服务暂时没有响应，请稍后再试。".into()),
            true,
        ),
        _ => return,
    };
    if done {
        m.hwnd = 0;
        m.target = None;
        PENDING.store(0, Ordering::Release);
    }
    drop(m);
    if done {
        unsafe {
            KillTimer(hwnd, TIMEOUT);
            EnableWindow(GetDlgItem(hwnd, TEST), 1);
        }
    }
    show_now(hwnd, &report);
}

fn show_now(hwnd: HWND, report: &Report) {
    let mut t = SYSTEMTIME::default();
    unsafe {
        GetLocalTime(&mut t);
    }
    let stamp = format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond);
    display(hwnd, report, &stamp);
}

unsafe extern "system" fn choose(hwnd: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                let adapters = BOX.lock().unwrap().available.clone();
                let can_test = !adapters.is_empty()
                    && !tray::paused()
                    && !tray::options().is_some_and(|o| o.dry_run);
                let combo = GetDlgItem(hwnd, TARGET);
                let mut ready = can_test;
                if can_test {
                    for (_, label) in &adapters {
                        let text: Vec<_> = label.encode_utf16().chain([0]).collect();
                        if SendMessageW(combo, CB_ADDSTRING, 0, text.as_ptr() as isize) < 0 {
                            ready = false;
                        }
                    }
                } else {
                    let reason = if tray::paused() {
                        "守护已暂停，请先恢复守护"
                    } else if adapters.is_empty() {
                        "当前没有已连接的 Wi-Fi"
                    } else {
                        "只观察模式，无法执行真实测试"
                    };
                    let text: Vec<_> = reason.encode_utf16().chain([0]).collect();
                    SendMessageW(combo, CB_ADDSTRING, 0, text.as_ptr() as isize);
                }
                SendMessageW(combo, CB_SETCURSEL, 0, 0);
                EnableWindow(combo, i32::from(ready && adapters.len() > 1));
                EnableWindow(GetDlgItem(hwnd, REAL), i32::from(ready));
                windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(GetDlgItem(
                    hwnd, IDCANCEL,
                ));
                return 0;
            }
            WM_COMMAND if wp == REAL as usize => {
                let pos = SendDlgItemMessageW(hwnd, TARGET, CB_GETCURSEL, 0, 0);
                if pos >= 0 {
                    EndDialog(hwnd, 10 + pos);
                }
            }
            WM_COMMAND if wp == SIMULATE as usize => {
                EndDialog(hwnd, 1);
            }
            WM_COMMAND if wp == IDCANCEL as usize => {
                EndDialog(hwnd, 0);
            }
            WM_CLOSE => {
                EndDialog(hwnd, 0);
            }
            _ => return 0,
        }
    }
    1
}

fn test_options(hwnd: HWND) {
    if BOX.lock().unwrap().hwnd != 0 {
        return;
    }
    let choice = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(null_mut()),
            204usize as PCWSTR,
            hwnd,
            Some(choose),
            0,
        )
    };
    if WINDOW.get() != hwnd {
        return;
    }
    match choice {
        1 => show_now(hwnd, &guard::simulation::internet()),
        10.. => {
            let id = BOX
                .lock()
                .unwrap()
                .available
                .get((choice - 10) as usize)
                .map(|v| v.0);
            if let Some(id) = id {
                begin(hwnd, Some(id));
            }
        }
        -1 => tray::error("无法打开测试窗口。"),
        _ => {}
    }
}

// 标题使用系统对话框字体的加粗版本，随窗口销毁。
fn title_font(hwnd: HWND) {
    unsafe {
        let original = SendDlgItemMessageW(hwnd, TITLE, WM_GETFONT, 0, 0);
        let mut desc = LOGFONTW::default();
        if GetObjectW(
            original as _,
            size_of::<LOGFONTW>() as i32,
            (&mut desc as *mut LOGFONTW).cast(),
        ) != 0
        {
            desc.lfWeight = FW_BOLD as i32;
            desc.lfHeight = desc.lfHeight * 6 / 5;
            let font = CreateFontIndirectW(&desc);
            if !font.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, font as isize);
                SendDlgItemMessageW(hwnd, TITLE, WM_SETFONT, font as usize, 1);
            }
        }
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, _lp: LPARAM) -> LRESULT {
    match msg {
        WM_INITDIALOG => {
            title_font(hwnd);
            WINDOW.set(hwnd);
            BOX.lock().unwrap().available.clear();
            begin(hwnd, None);
        }
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC => unsafe {
            SetTextColor(wp as _, GetSysColor(COLOR_WINDOWTEXT));
            SetBkColor(wp as _, GetSysColor(COLOR_WINDOW));
            return GetSysColorBrush(COLOR_WINDOW) as isize;
        },
        RECEIVED => consume(hwnd, Some(wp)),
        WM_TIMER if wp == TIMEOUT => consume(hwnd, None),
        WM_COMMAND if wp == TEST as usize => test_options(hwnd),
        WM_COMMAND if wp == IDCANCEL as usize => unsafe {
            DestroyWindow(hwnd);
        },
        WM_CLOSE => unsafe {
            DestroyWindow(hwnd);
        },
        WM_NCDESTROY => {
            WINDOW.set(null_mut());
            let mut m = BOX.lock().unwrap();
            m.hwnd = 0;
            m.reply = None;
            m.available.clear();
            m.target = None;
            PENDING.store(0, Ordering::Release);
            drop(m);
            unsafe {
                let font = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if font != 0 {
                    DeleteObject(font as _);
                }
            }
            return 0;
        }
        _ => return 0,
    }
    1
}

pub fn activate() -> bool {
    let hwnd = WINDOW.get();
    if hwnd.is_null() {
        return false;
    }
    tray::activate(hwnd);
    true
}

pub fn dispatch(message: &MSG) -> bool {
    let hwnd = WINDOW.get();
    !hwnd.is_null() && unsafe { IsDialogMessageW(hwnd, message) != 0 }
}

// 非模态结果窗口不会禁用托盘，用户切到其他应用后仍可使用菜单。
pub fn open(owner: HWND) -> io::Result<()> {
    if activate() {
        return Ok(());
    }
    unsafe {
        let hwnd = CreateDialogParamW(
            GetModuleHandleW(null_mut()),
            TEMPLATE,
            owner,
            Some(procedure),
            0,
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    fn read(hwnd: HWND) -> String {
        let mut buf = [0u16; 256];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..len as usize])
    }
    fn report() -> Report {
        Report {
            icon: Icon::Online,
            title: "Wi-Fi 已连接",
            body: "模拟连接".into(),
        }
    }
    fn receive(hwnd: HWND, serial: usize) {
        let mut msg = MSG::default();
        unsafe {
            assert_ne!(
                PeekMessageW(&mut msg, hwnd, RECEIVED, RECEIVED, PM_REMOVE),
                0
            );
            assert_eq!(msg.wParam, serial);
            DispatchMessageW(&msg);
        }
    }
    #[test]
    #[ignore = "需要交互式 Windows 桌面"]
    fn modeless_check_and_trial_lifecycle() {
        unsafe {
            open(null_mut()).unwrap();
            let hwnd = WINDOW.get();
            let first = take().unwrap();
            let button = GetDlgItem(hwnd, TEST);
            assert_eq!(read(button), "测试功能");
            assert_eq!(IsWindowEnabled(button), 0);
            finish(first, report());
            receive(hwnd, first);
            assert_ne!(IsWindowEnabled(button), 0);
            assert_eq!(read(GetDlgItem(hwnd, TITLE)), "Wi-Fi 已连接");
            open(null_mut()).unwrap();
            assert_eq!(WINDOW.get(), hwnd);
            assert!(take().is_none());
            begin(hwnd, Some(Id::default()));
            let test = take().unwrap();
            assert!(target(test).is_some());
            progress(test, report());
            receive(hwnd, test);
            assert_eq!(IsWindowEnabled(button), 0);
            SendMessageW(hwnd, WM_TIMER, TIMEOUT, 0);
            assert!(read(GetDlgItem(hwnd, BODY)).contains("没有响应"));
            assert_ne!(IsWindowEnabled(button), 0);
            begin(hwnd, None);
            let last = take().unwrap();
            finish(test, report());
            assert!(BOX.lock().unwrap().reply.is_none());
            finish(last, report());
            receive(hwnd, last);
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
            assert!(WINDOW.get().is_null());
            assert_eq!(IsWindow(hwnd), 0);
        }
    }
}
