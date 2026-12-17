//! 原生 Windows 通知区域。消息线程只在收到消息时运行，菜单打开时网络线程仍在守护。
use crate::{Options, banner, check_ui, control, history_ui, settings, startup, wlan};
use std::{
    cell::Cell,
    io,
    mem::size_of,
    ptr::{null, null_mut},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const CLASS: PCWSTR = w!("WifiGuard.Tray.1");
const CALLBACK: u32 = WM_APP + 1;
const UPDATE: u32 = WM_APP + 2;
const SHOW_MENU: u32 = WM_APP + 3;
const RETRY_TIMER: usize = 1;
const KEY_SELECT: u32 = NIN_SELECT + 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Icon {
    App = 101,
    Online = 102,
    Retry = 103,
    Paused = 104,
}

#[derive(Clone, PartialEq, Eq)]
struct View {
    icon: Icon,
    text: String,
}

struct Shared {
    hwnd: usize,
    recreated: u32,
    view: Mutex<View>,
    original: Options,
    options: Mutex<Options>,
}
static UI: OnceLock<Shared> = OnceLock::new();
static PAUSED: AtomicBool = AtomicBool::new(false);
thread_local! {
    static IN_MENU: Cell<bool> = const { Cell::new(false) };
    static ADDED: Cell<bool> = const { Cell::new(false) };
    static MODERN: Cell<bool> = const { Cell::new(true) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

pub fn paused() -> bool {
    PAUSED.load(Ordering::Acquire)
}

pub fn options() -> Option<Options> {
    UI.get().map(|ui| ui.options.lock().unwrap().clone())
}

pub fn publish(icon: Icon, text: String) {
    if let Some(ui) = UI.get() {
        let mut current = ui.view.lock().unwrap();
        let next = View { icon, text };
        if *current != next {
            *current = next;
            drop(current);
            // 只传递消息号，不跨线程借用字符串或传递裸指针。
            unsafe {
                PostMessageW(ui.hwnd as HWND, UPDATE, 0, 0);
            }
        }
    }
}

pub fn error(text: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            w!("WiFi Guard"),
            MB_ICONERROR | MB_OK,
        );
    }
}

pub fn show_existing() -> bool {
    // 再次双击唤出已有实例，方便找到被折叠到溢出区域的图标。
    unsafe {
        let hwnd = FindWindowW(CLASS, null());
        if hwnd.is_null() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        if pid != 0 {
            AllowSetForegroundWindow(pid);
        }
        PostMessageW(hwnd, SHOW_MENU, 1, 0) != 0
    }
}

fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}

fn visible(ui: &Shared) -> View {
    let mut v = ui.view.lock().unwrap().clone();
    if paused() {
        v.icon = Icon::Paused;
        v.text = "守护已暂停".into();
    } else if ui.original.dry_run {
        v.text.insert_str(0, "只观察  ·  ");
    }
    v
}

fn refresh(hwnd: HWND) {
    let Some(ui) = UI.get() else {
        return;
    };
    let v = visible(ui);
    let mut d = data(hwnd);
    d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    d.uCallbackMessage = CALLBACK;
    let title = format!("WiFi Guard  ·  {}", v.text);
    for (dst, unit) in d.szTip[..127].iter_mut().zip(title.encode_utf16()) {
        *dst = unit;
    }
    // SAFETY: 此函数仅由窗口所有者调用。系统复制图标，随后释放 LoadImageW 创建的句柄。
    unsafe {
        SetWindowTextW(hwnd, d.szTip.as_ptr());
        let size = GetSystemMetrics(SM_CXSMICON).clamp(16, 64);
        d.hIcon = LoadImageW(
            GetModuleHandleW(null()),
            v.icon as usize as PCWSTR,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        );
        let mut ok = false;
        if !d.hIcon.is_null() {
            if ADDED.get() {
                ok = Shell_NotifyIconW(NIM_MODIFY, &d) != 0;
            }
            if !ok {
                ok = Shell_NotifyIconW(NIM_ADD, &d) != 0;
                if ok {
                    d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                    MODERN.set(Shell_NotifyIconW(NIM_SETVERSION, &d) != 0);
                } else {
                    ok = Shell_NotifyIconW(NIM_MODIFY, &d) != 0;
                }
            }
            DestroyIcon(d.hIcon);
        }
        ADDED.set(ok);
        if ok {
            KillTimer(hwnd, RETRY_TIMER);
        } else {
            SetTimer(hwnd, RETRY_TIMER, 5000, None);
        }
    }
}

struct Menu(HMENU);
impl Menu {
    fn new() -> Option<Self> {
        let h = unsafe { CreatePopupMenu() };
        (!h.is_null()).then_some(Self(h))
    }
    fn append(&self, flags: u32, id: usize, s: &str) {
        let name = wide(&s.replace('&', "&&"));
        unsafe {
            AppendMenuW(self.0, flags, id, name.as_ptr());
        }
    }
    fn separator(&self) {
        self.append(MF_SEPARATOR, 0, "");
    }
    fn choice(&self, id: usize, enabled: bool, text: &str) {
        self.append(if enabled { MF_CHECKED } else { MF_STRING }, id, text);
    }
}
impl Drop for Menu {
    fn drop(&mut self) {
        unsafe {
            DestroyMenu(self.0);
        }
    }
}

const PAUSE: usize = 1;
const CHECK: usize = 2;
const EXIT: usize = 3;

const INTERNET: usize = 5;
const NETWORKS: usize = 6;
const STARTUP: usize = 7;
const HISTORY: usize = 8;

fn edit_networks(hwnd: HWND, opt: &Options) -> io::Result<()> {
    let mut adapters = wlan::Session::open()?.adapters()?;
    adapters.retain(|a| {
        opt.adapter
            .as_ref()
            .is_none_or(|name| a.name.eq_ignore_ascii_case(name))
    });
    let adapter = match adapters.as_slice() {
        [] => return Err(io::Error::other("当前没有可用的无线网卡，请检查后重试。")),
        [one] => one,
        several => {
            let menu = Menu::new().ok_or_else(io::Error::last_os_error)?;
            menu.append(MF_GRAYED, 0, "选择无线网卡");
            menu.separator();
            for (i, a) in several.iter().enumerate() {
                menu.append(MF_STRING, i + 1, &a.name);
            }
            let mut p = POINT::default();
            let selected = unsafe {
                GetCursorPos(&mut p);
                SetForegroundWindow(hwnd);
                TrackPopupMenu(
                    menu.0,
                    TPM_RETURNCMD
                        | TPM_NONOTIFY
                        | TPM_RIGHTBUTTON
                        | TPM_BOTTOMALIGN
                        | TPM_RIGHTALIGN,
                    p.x,
                    p.y,
                    0,
                    hwnd,
                    null(),
                ) as usize
            };
            let Some(chosen) = several.get(selected.wrapping_sub(1)) else {
                return Ok(());
            };
            chosen
        }
    };
    unsafe {
        SetForegroundWindow(hwnd);
    }
    settings::open(hwnd, adapter)
}

fn popup(hwnd: HWND, ui: &Shared) {
    let Some(menu) = Menu::new() else {
        return;
    };
    let state = visible(ui);
    let mut opt = ui.options.lock().unwrap().clone();
    menu.append(MF_GRAYED, 0, &format!("WiFi Guard  ·  {}", state.text));
    menu.separator();
    menu.append(
        MF_STRING,
        PAUSE,
        if paused() {
            "恢复守护"
        } else {
            "暂停守护"
        },
    );
    menu.append(MF_STRING, CHECK, "立即检查");
    menu.append(MF_STRING, HISTORY, "重连记录…");
    menu.separator();
    if opt.profile.is_some() || opt.last_only {
        menu.append(MF_GRAYED, 0, "重连网络（启动参数已指定）");
    } else {
        menu.append(MF_STRING, NETWORKS, "重连网络…");
    }
    menu.choice(INTERNET, opt.internet, "外网修复（自动识别）");
    let startup_status = startup::enabled();
    match &startup_status {
        Ok(enabled) => menu.choice(STARTUP, *enabled, "开机自启动（登录后）"),
        Err(_) => menu.append(MF_STRING, STARTUP, "开机自启动（查看异常）"),
    }
    menu.separator();
    menu.append(MF_STRING, EXIT, "退出 WiFi Guard");
    let mut p = POINT::default();
    // SAFETY: 菜单及隐藏窗口均归本线程所有。跟踪菜单期间系统可以重入窗口过程。
    let selected = unsafe {
        GetCursorPos(&mut p);
        SetForegroundWindow(hwnd);
        let item = TrackPopupMenu(
            menu.0,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN | TPM_RIGHTALIGN,
            p.x,
            p.y,
            0,
            hwnd,
            null(),
        );
        PostMessageW(hwnd, WM_NULL, 0, 0);
        Shell_NotifyIconW(NIM_SETFOCUS, &data(hwnd));
        item as usize
    };
    match selected {
        EXIT => control::request_stop(),
        PAUSE => {
            PAUSED.fetch_xor(true, Ordering::AcqRel);
            refresh(hwnd);
            control::wake();
        }
        CHECK => {
            if let Err(e) = check_ui::open(hwnd) {
                error(&format!("无法打开网络检查窗口。\n{e}"));
            }
        }
        HISTORY => {
            if let Err(e) = history_ui::open(hwnd) {
                error(&format!("无法打开重连记录。\n{e}"));
            }
        }
        STARTUP => match startup_status.and_then(|was| startup::set(!was).map(|_| !was)) {
            Ok(true) => banner::show(
                hwnd,
                "已开启开机自启动",
                "下次登录 Windows 时将自动在后台运行。",
            ),
            Ok(false) => banner::show(hwnd, "已关闭开机自启动", "本次守护将继续运行。"),
            Err(e) => error(&format!("无法更改开机自启动。\n{e}")),
        },
        NETWORKS => {
            if let Err(err) = edit_networks(hwnd, &opt) {
                error(&format!("无法完成重连网络设置。\n{err}"));
            }
        }
        INTERNET => {
            opt.internet = !opt.internet;
            opt.via = None;
            if opt.internet
                && !opt.dry_run
                && unsafe {
                    MessageBoxW(
                        hwnd,
                        w!(
                            "程序会自动识别 Wi-Fi 的联网状态。持续失去外网至少 60 秒后，可能短暂断开并重连 Wi-Fi。\nWindows 可能要求位置权限以核实当前网络。\n\n启用外网修复？"
                        ),
                        w!("WiFi Guard"),
                        MB_YESNO | MB_ICONINFORMATION | MB_DEFBUTTON2,
                    )
                } != IDYES
            {
                return;
            }
            if opt.remember_repair {
                if let Err(e) = crate::preferences::save_repair(opt.internet) {
                    if !opt.internet {
                        *ui.options.lock().unwrap() = opt;
                        control::wake();
                        error(&format!(
                            "本次已关闭外网修复，下次启动的设置未能保存。\n{e}"
                        ));
                    } else {
                        error(&format!("无法保存设置，外网修复未开启。\n{e}"));
                    }
                    return;
                }
                if opt.internet {
                    banner::show(
                        hwnd,
                        "已开启外网修复",
                        "将自动判断联网状态，下次启动仍然生效。",
                    );
                } else {
                    banner::show(hwnd, "已关闭外网修复", "Wi-Fi 掉线后仍将自动重连。");
                }
            }
            *ui.options.lock().unwrap() = opt;
            control::wake();
        }
        _ => {}
    }
}

pub fn activate(hwnd: HWND) {
    // 设置或确认框可能盖在其所有者上。优先恢复用户真正可以操作的窗口。
    unsafe {
        let popup = GetLastActivePopup(hwnd);
        let target = if !popup.is_null()
            && IsWindowVisible(popup) != 0
            && GetWindowLongPtrW(popup, GWL_EXSTYLE) & WS_EX_NOACTIVATE as isize == 0
        {
            popup
        } else {
            hwnd
        };
        if IsIconic(target) != 0 {
            ShowWindow(target, SW_RESTORE);
        }
        BringWindowToTop(target);
        SetForegroundWindow(target);
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(ui) = UI.get() else {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    };
    match msg {
        m if ui.recreated != 0 && m == ui.recreated => {
            ADDED.set(false);
            refresh(hwnd);
        }
        UPDATE | WM_DPICHANGED | WM_DISPLAYCHANGE => refresh(hwnd),
        WM_TIMER if wp == RETRY_TIMER => refresh(hwnd),
        CALLBACK | SHOW_MENU => {
            if msg == SHOW_MENU && wp == 1 && (check_ui::activate() || history_ui::activate()) {
                return 0;
            }
            if msg == SHOW_MENU && wp == 1 {
                banner::show(hwnd, "WiFi Guard 已在运行", &visible(ui).text);
            }
            let event = (lp as u32) & 0xffff;
            let invoked = if MODERN.get() {
                matches!(event, NIN_SELECT | KEY_SELECT | WM_CONTEXTMENU)
            } else {
                matches!(event, WM_LBUTTONUP | WM_RBUTTONUP)
            };
            if msg == SHOW_MENU || invoked {
                let active = unsafe { GetLastActivePopup(hwnd) };
                if !active.is_null()
                    && active != hwnd
                    && unsafe { IsWindowVisible(active) != 0 }
                    && (IN_MENU.get()
                        || unsafe {
                            windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(active)
                                == 0
                        })
                {
                    activate(active);
                } else if !IN_MENU.replace(true) {
                    popup(hwnd, ui);
                    IN_MENU.set(false);
                }
            }
        }
        WM_CLOSE => unsafe {
            if IN_MENU.get() {
                EndMenu();
            }
            DestroyWindow(hwnd);
        },
        WM_DESTROY => unsafe {
            Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
            control::request_stop();
            PostQuitMessage(0);
        },
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

fn create(opt: Options) -> io::Result<()> {
    // 使用不可见的顶层工具窗口接收资源管理器重启广播，不创建任务栏按钮。
    unsafe {
        let instance = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            w!("WiFi Guard"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        let ui = Shared {
            hwnd: hwnd as usize,
            recreated: RegisterWindowMessageW(w!("TaskbarCreated")),
            view: Mutex::new(View {
                icon: Icon::App,
                text: "正在启动".into(),
            }),
            original: opt.clone(),
            options: Mutex::new(opt),
        };
        UI.set(ui).map_err(|_| io::Error::other("托盘已初始化"))?;
        refresh(hwnd);
        if UI.get().is_some_and(|ui| ui.original.notify_start) {
            banner::show(
                hwnd,
                "WiFi Guard 已启动",
                "正在后台守护 Wi-Fi，点击托盘盾牌可管理。",
            );
        }
    }
    Ok(())
}

pub struct Tray(Option<thread::JoinHandle<()>>);
impl Tray {
    pub fn start(opt: Options) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel(1);
        let handle = thread::Builder::new().name("tray".into()).spawn(move || {
            let status = create(opt);
            let ok = status.is_ok();
            if tx.send(status).is_err() || !ok {
                return;
            }
            drop(tx);
            let mut m = MSG::default();
            unsafe {
                while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                    if check_ui::dispatch(&m) || history_ui::dispatch(&m) {
                        continue;
                    }
                    TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
            control::request_stop();
        })?;
        rx.recv()
            .map_err(|_| io::Error::other("托盘初始化失败"))??;
        Ok(Self(Some(handle)))
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        if let Some(ui) = UI.get() {
            unsafe {
                PostMessageW(ui.hwnd as HWND, WM_CLOSE, 0, 0);
            }
        }
        if let Some(thread) = self.0.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
#[test]
#[ignore = "需要交互式 Windows 桌面和 Explorer 托盘"]
fn explorer_tray_lifecycle() {
    use std::time::Duration;
    use windows_sys::Win32::Foundation::RECT;
    let tray = Tray::start(Options::default()).unwrap();
    let ui = UI.get().unwrap();
    let hwnd = ui.hwnd as HWND;
    let id = NOTIFYICONIDENTIFIER {
        cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    let mut rect = RECT::default();
    for icon in [Icon::App, Icon::Online, Icon::Retry, Icon::Paused] {
        publish(icon, "测试".into());
        unsafe {
            SendMessageW(hwnd, UPDATE, 0, 0);
            assert_eq!(IsWindowVisible(hwnd), 0);
            let mut found = false;
            for _ in 0..30 {
                if Shell_NotifyIconGetRect(&id, &mut rect) >= 0 {
                    found = true;
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            assert!(found, "Explorer 未注册托盘图标");
        }
    }
    unsafe {
        SendMessageW(hwnd, ui.recreated, 0, 0);
    }
    assert!(unsafe { Shell_NotifyIconGetRect(&id, &mut rect) } >= 0);
    drop(tray);
    assert_eq!(unsafe { IsWindow(hwnd) }, 0);
}
