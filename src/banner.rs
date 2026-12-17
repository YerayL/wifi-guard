//! 由托盘消息线程管理的短时提示。无激活、无额外线程，关闭时一并销毁定时器。
use std::{cell::Cell, mem::size_of, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::*,
    },
    core::PCWSTR,
};

const DIALOG: PCWSTR = 203usize as PCWSTR;
const TITLE: i32 = 231;
const TEXT: i32 = 232;
const TIMER: usize = 1;
const LIFETIME_MS: u32 = 3_500;

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn bold_title(hwnd: HWND) {
    // 复用资源按系统 DPI 建立的字体，只调整字重。只有新创建的字体归本窗口所有。
    unsafe {
        let title = GetDlgItem(hwnd, TITLE);
        let base = SendMessageW(title, WM_GETFONT, 0, 0) as HFONT;
        let mut spec = LOGFONTW::default();
        if GetObjectW(
            base,
            size_of::<LOGFONTW>() as i32,
            (&mut spec as *mut LOGFONTW).cast(),
        ) != 0
        {
            spec.lfWeight = FW_BOLD as i32;
            let font = CreateFontIndirectW(&spec);
            if !font.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, font as isize);
                SendMessageW(title, WM_SETFONT, font as usize, 0);
            }
        }
    }
}

unsafe extern "system" fn dialog(hwnd: HWND, msg: u32, wp: WPARAM, _: LPARAM) -> LRESULT {
    // SAFETY: 所有控件、字体和窗口均由当前托盘线程创建、使用和回收。
    unsafe {
        match msg {
            WM_INITDIALOG => {
                bold_title(hwnd);
                0
            }
            WM_CTLCOLORDLG | WM_CTLCOLORSTATIC => {
                SetBkMode(wp as HDC, TRANSPARENT as i32);
                SetTextColor(wp as HDC, GetSysColor(COLOR_WINDOWTEXT));
                GetSysColorBrush(COLOR_WINDOW) as isize
            }
            WM_MOUSEACTIVATE => {
                SetWindowLongPtrW(hwnd, DWLP_MSGRESULT as i32, MA_NOACTIVATE as isize);
                1
            }
            WM_TIMER if wp == TIMER => {
                DestroyWindow(hwnd);
                1
            }
            WM_COMMAND if (wp >> 16) as u32 != STN_CLICKED => 0,
            WM_LBUTTONUP | WM_COMMAND | WM_CLOSE => {
                DestroyWindow(hwnd);
                1
            }
            WM_NCDESTROY => {
                KillTimer(hwnd, TIMER);
                let font = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as HFONT;
                if !font.is_null() {
                    DeleteObject(font);
                }
                if WINDOW.get() == hwnd {
                    WINDOW.set(null_mut());
                }
                0
            }
            _ => 0,
        }
    }
}

pub fn show(owner: HWND, title: &str, message: &str) {
    // SAFETY: 同线程同步设置文本，窗口不保存 Rust 字符串指针。工作区排除任务栏。
    unsafe {
        let old = WINDOW.replace(null_mut());
        if !old.is_null() {
            DestroyWindow(old);
        }
        let hwnd = CreateDialogParamW(GetModuleHandleW(null_mut()), DIALOG, owner, Some(dialog), 0);
        if hwnd.is_null() {
            return;
        }
        WINDOW.set(hwnd);
        let title = wide(title);
        SetWindowTextW(hwnd, title.as_ptr());
        SetDlgItemTextW(hwnd, TITLE, title.as_ptr());
        SetDlgItemTextW(hwnd, TEXT, wide(message).as_ptr());

        let mut area = RECT::default();
        let mut rect = RECT::default();
        let mut gap = RECT {
            right: 8,
            bottom: 7,
            ..Default::default()
        };
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0) == 0
            || GetWindowRect(hwnd, &mut rect) == 0
            || MapDialogRect(hwnd, &mut gap) == 0
            || SetTimer(hwnd, TIMER, LIFETIME_MS, None) == 0
            || SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                (area.right - gap.right - (rect.right - rect.left)).max(area.left),
                (area.bottom - gap.bottom - (rect.bottom - rect.top)).max(area.top),
                0,
                0,
                SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW,
            ) == 0
        {
            DestroyWindow(hwnd);
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "需要交互式 Windows 桌面，短暂显示测试提示"]
fn banner_replaces_previous_and_expires() {
    use std::time::{Duration, Instant};
    unsafe {
        show(
            null_mut(),
            "WiFi Guard 已启动",
            "正在后台守护 Wi-Fi，点击托盘盾牌可管理。",
        );
        let first = WINDOW.get();
        assert_ne!(IsWindowVisible(first), 0);
        assert_ne!(GetForegroundWindow(), first);
        show(
            null_mut(),
            "已开启开机自启动",
            "下次登录 Windows 时将自动在后台运行。",
        );
        let second = WINDOW.get();
        assert_ne!(IsWindowVisible(second), 0);
        assert_eq!(IsWindow(first), 0);
        SendMessageW(second, WM_LBUTTONUP, 0, 0);
        assert!(WINDOW.get().is_null());

        show(null_mut(), "WiFi Guard", "测试提示将自动关闭。");
        assert!(!WINDOW.get().is_null());
        let start = Instant::now();
        let mut msg = MSG::default();
        while !WINDOW.get().is_null() && start.elapsed() < Duration::from_secs(6) {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&msg);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(WINDOW.get().is_null());
    }
}
