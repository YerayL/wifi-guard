//! 重连记录使用独立的无模式窗口。只在窗口存在时检查修订号，记录有变化才重绘。
use crate::{
    history::{self, Entry},
    tray,
};
use std::{
    cell::{Cell, RefCell},
    io,
    mem::size_of,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const TEMPLATE: PCWSTR = 205usize as PCWSTR;
const SUMMARY: i32 = 250;
const LIST: i32 = 251;
const TITLE: i32 = 252;
const DETAILS: i32 = 253;
const CLEAR: i32 = 254;
const EMPTY: i32 = 255;
const TIMER: usize = 1;

thread_local! {
    static WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static ROWS: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
    static REVISION: Cell<u64> = const { Cell::new(0) };
    static UPDATING: Cell<bool> = const { Cell::new(false) };
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn set_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        SetDlgItemTextW(hwnd, id, wide(text).as_ptr());
    }
}

fn init_controls() -> io::Result<()> {
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES,
    };
    if unsafe { InitCommonControlsEx(&classes) } == 0 {
        return Err(io::Error::other("无法初始化重连记录列表"));
    }
    Ok(())
}

fn init_list(list: HWND) -> bool {
    let flags = LVS_EX_FULLROWSELECT | LVS_EX_LABELTIP | LVS_EX_DOUBLEBUFFER;
    // SAFETY: 所有列名、行文本均由列表控件在同步消息中复制。
    unsafe {
        SetWindowTheme(list, w!("Explorer"), null());
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            flags as usize,
            flags as isize,
        );
        for (i, title) in ["发生时间", "Wi-Fi 网络", "重连原因", "结果"]
            .iter()
            .enumerate()
        {
            let mut text = wide(title);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: 100,
                pszText: text.as_mut_ptr(),
                ..Default::default()
            };
            if SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                i,
                (&col as *const LVCOLUMNW) as isize,
            ) == -1
            {
                return false;
            }
        }
    }
    true
}

fn resize_columns(list: HWND) {
    let mut rect = RECT::default();
    unsafe {
        GetClientRect(list, &mut rect);
        let width = (rect.right - 3).max(0);
        let mut start = 0;
        for (i, end) in [26, 48, 79, 100].into_iter().enumerate() {
            let next = width * end / 100;
            SendMessageW(list, LVM_SETCOLUMNWIDTH, i, (next - start) as isize);
            start = next;
        }
    }
}

fn selected(list: HWND) -> Option<usize> {
    let index = unsafe { SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
    usize::try_from(index).ok()
}

fn select(list: HWND, index: usize) {
    let flags = LVIS_SELECTED | LVIS_FOCUSED;
    let item = LVITEMW {
        state: flags,
        stateMask: flags,
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            list,
            LVM_SETITEMSTATE,
            index,
            (&item as *const LVITEMW) as isize,
        );
        SendMessageW(list, LVM_ENSUREVISIBLE, index, 0);
    }
}

fn details(hwnd: HWND, list: HWND) {
    let index = selected(list);
    // 发送窗口消息可能重入。先释放行数据的借用，再更新控件。
    let value = ROWS.with_borrow(|rows| match index.and_then(|i| rows.get(i)) {
        Some(row) => format!(
            "{}  ·  {}  ·  {}\r\n重连原因  ·  {}\r\n{}",
            row.time, row.network, row.result, row.reason, row.detail
        ),
        None if rows.is_empty() => "发生重连后，这里会显示网络名称、触发原因和连接结果。".into(),
        None => "选择上方记录查看详细信息。".into(),
    });
    unsafe {
        let edit = GetDlgItem(hwnd, DETAILS);
        ShowScrollBar(edit, SB_VERT, 1);
        set_text(hwnd, DETAILS, &value);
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

fn fill(list: HWND, rows: &[Entry]) -> bool {
    for (i, row) in rows.iter().enumerate() {
        for (j, field) in [&row.time, &row.network, &row.reason, &row.result]
            .iter()
            .enumerate()
        {
            let mut text = wide(field);
            let item = LVITEMW {
                mask: LVIF_TEXT,
                iItem: i as i32,
                iSubItem: j as i32,
                pszText: text.as_mut_ptr(),
                ..Default::default()
            };
            let value = (&item as *const LVITEMW) as isize;
            unsafe {
                if j == 0 {
                    if SendMessageW(list, LVM_INSERTITEMW, 0, value) != i as isize {
                        return false;
                    }
                } else if SendMessageW(list, LVM_SETITEMTEXTW, i, value) == 0 {
                    return false;
                }
            }
        }
    }
    true
}

fn render(hwnd: HWND, rows: Vec<Entry>, volatile: bool) {
    let list = unsafe { GetDlgItem(hwnd, LIST) };
    let old = selected(list);
    // 在看历史条目时保留选中项，在首行时自动跟踪最新记录。
    let index = ROWS
        .with_borrow(|previous| {
            let entry = previous.get(old.filter(|i| *i > 0)?)?;
            rows.iter().position(|row| row == entry)
        })
        .unwrap_or(0);
    UPDATING.set(true);
    let count = rows.len();
    unsafe {
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LVM_DELETEALLITEMS, 0, 0);
        let loaded = fill(list, &rows);
        let show = loaded && count != 0;
        ROWS.replace(if loaded { rows } else { Vec::new() });
        if show {
            select(list, index);
        }
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        ShowWindow(list, if show { SW_SHOWNA } else { SW_HIDE });
        ShowWindow(
            GetDlgItem(hwnd, EMPTY),
            if show { SW_HIDE } else { SW_SHOWNA },
        );
        EnableWindow(GetDlgItem(hwnd, CLEAR), (count > 0 || volatile).into());
        resize_columns(list);
        windows_sys::Win32::Graphics::Gdi::InvalidateRect(list, null(), 1);
        let storage = if volatile {
            "本机存储受限，新增记录仅保存在本次运行中"
        } else {
            "仅保存在本机，最多 100 条"
        };
        set_text(
            hwnd,
            SUMMARY,
            &format!("共 {count} 条   ·   最新记录在前   ·   {storage}"),
        );
        set_text(
            hwnd,
            EMPTY,
            if loaded {
                "暂无重连记录"
            } else {
                "无法显示记录，请关闭后重新打开。"
            },
        );
        set_text(hwnd, TITLE, if show { "记录详情" } else { "记录说明" });
    }
    UPDATING.set(false);
    details(hwnd, list);
}

fn refresh(hwnd: HWND) {
    REVISION.set(history::revision());
    render(hwnd, history::snapshot(), history::volatile());
}

fn confirm_clear(hwnd: HWND) {
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            w!(
                "确定清空这台电脑上的所有重连记录？\n\n清空后无法恢复。已保存的 Wi-Fi 和重连设置会保留。"
            ),
            w!("清空重连记录"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        )
    };
    if answer == IDYES && WINDOW.get() == hwnd {
        if let Err(e) = history::clear() {
            tray::error(&format!("未能清空全部记录。\n{e}"));
        }
        refresh(hwnd);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_INITDIALOG => {
                if !init_list(GetDlgItem(hwnd, LIST)) {
                    return 0;
                }
                WINDOW.set(hwnd);
                // 单元测试使用合成行，不接触本机记录。
                if lp == 0 {
                    refresh(hwnd);
                    SetTimer(hwnd, TIMER, 1000, None);
                    if ROWS.with_borrow(Vec::is_empty) {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(GetDlgItem(
                            hwnd, IDCANCEL,
                        ));
                        return 0;
                    }
                }
            }
            WM_TIMER if wp == TIMER => {
                if REVISION.get() != history::revision() {
                    refresh(hwnd);
                }
            }
            WM_NOTIFY if wp == LIST as usize && lp != 0 && !UPDATING.get() => {
                let list = GetDlgItem(hwnd, LIST);
                let head = &*(lp as *const NMHDR);
                if head.hwndFrom == list && head.code == LVN_ITEMCHANGED {
                    let event = &*(lp as *const NMLISTVIEW);
                    if (event.uNewState ^ event.uOldState) & LVIS_SELECTED != 0 {
                        details(hwnd, list);
                    }
                }
                return 0;
            }
            WM_SIZE => {
                resize_columns(GetDlgItem(hwnd, LIST));
                return 0;
            }
            WM_COMMAND if wp == CLEAR as usize => confirm_clear(hwnd),
            WM_COMMAND if wp == IDCANCEL as usize => {
                DestroyWindow(hwnd);
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
            }
            WM_NCDESTROY => {
                KillTimer(hwnd, TIMER);
                WINDOW.set(null_mut());
                ROWS.replace(Vec::new());
                return 0;
            }
            _ => return 0,
        }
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

pub fn open(owner: HWND) -> io::Result<()> {
    if activate() {
        return Ok(());
    }
    init_controls()?;
    unsafe {
        let hwnd = CreateDialogParamW(
            GetModuleHandleW(null()),
            TEMPLATE,
            owner,
            Some(procedure),
            0,
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        if WINDOW.get() != hwnd {
            DestroyWindow(hwnd);
            return Err(io::Error::other("无法初始化重连记录窗口"));
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "需要 Windows 桌面和嵌入的对话框资源"]
fn list_updates_preserve_selection_and_show_empty_state() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    let row = |network: &str| Entry {
        time: "2026-01-01 09:00:00".into(),
        network: network.into(),
        reason: "无线连接中断".into(),
        result: "已恢复".into(),
        detail: "测试详情".into(),
    };
    init_controls().unwrap();
    unsafe {
        let hwnd = CreateDialogParamW(
            GetModuleHandleW(null()),
            TEMPLATE,
            null_mut(),
            Some(procedure),
            1,
        );
        assert!(!hwnd.is_null());
        assert_eq!(hwnd, WINDOW.get());
        let list = GetDlgItem(hwnd, LIST);
        render(hwnd, vec![row("最近"), row("旧记录 & 家")], false);
        assert_eq!(SendMessageW(list, LVM_GETITEMCOUNT, 0, 0), 2);
        select(list, 1);
        render(
            hwnd,
            vec![row("最新"), row("最近"), row("旧记录 & 家")],
            false,
        );
        assert_eq!(selected(list), Some(2));
        let mut buf = [0u16; 256];
        let len = GetDlgItemTextW(hwnd, DETAILS, buf.as_mut_ptr(), buf.len() as i32);
        assert!(String::from_utf16_lossy(&buf[..len as usize]).contains("旧记录 & 家"));
        render(hwnd, Vec::new(), false);
        assert_eq!(SendMessageW(list, LVM_GETITEMCOUNT, 0, 0), 0);
        assert_eq!(IsWindowEnabled(GetDlgItem(hwnd, CLEAR)), 0);
        SendMessageW(hwnd, WM_CLOSE, 0, 0);
        assert!(WINDOW.get().is_null());
    }
}
