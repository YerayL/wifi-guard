//! 用 Windows 自带的列表复选框编辑重连范围。只在打开设置时加载完整配置列表。
use crate::{
    control,
    preferences::{self, Mode, Rules},
    wlan::{Adapter, Network, Session},
};
use std::{
    cell::{Cell, RefCell},
    io,
    mem::size_of,
    ptr::null,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const DIALOG: PCWSTR = 201usize as PCWSTR;
const ADAPTER: i32 = 210;
const LAST: i32 = 211;
const AUTO: i32 = 212;
const SELECTED: i32 = 213;
const COUNT: i32 = 214;
const ALL: i32 = 215;
const NONE: i32 = 216;
const LIST: i32 = 217;
const NOTE: i32 = 218;
const CHECKED: u32 = 2 << 12;
const UNCHECKED: u32 = 1 << 12;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Editor {
    adapter: String,
    items: Vec<(String, &'static str)>,
    initial: Rules,
    updating: Cell<bool>,
    result: RefCell<Option<Rules>>,
}

fn init_controls() -> io::Result<()> {
    let classes = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES,
    };
    if unsafe { InitCommonControlsEx(&classes) } == 0 {
        return Err(io::Error::other("无法初始化网络列表"));
    }
    Ok(())
}

pub fn open(owner: HWND, a: &Adapter) -> io::Result<()> {
    init_controls()?;
    let session = Session::open()?;
    let items = session
        .profiles(a.id)?
        .into_iter()
        .map(|name| {
            let label = match session.automatic(a.id, &name) {
                Ok(true) => "自动连接",
                Ok(false) => "手动连接",
                Err(_) => "未知",
            };
            (name, label)
        })
        .collect();
    drop(session);
    let initial = match preferences::load(a.id) {
        Ok(rules) => rules,
        Err(e) => {
            let msg = wide(&format!(
                "原设置无法读取，已暂停该网卡的重连。\n请重新选择并保存。\n\n{e}"
            ));
            unsafe {
                MessageBoxW(
                    owner,
                    msg.as_ptr(),
                    w!("WiFi Guard"),
                    MB_OK | MB_ICONWARNING,
                );
            }
            Rules {
                mode: Mode::Selected,
                selected: vec![],
            }
        }
    };
    let editor = Editor {
        adapter: a.name.clone(),
        items,
        initial,
        updating: Cell::new(true),
        result: RefCell::new(None),
    };
    // SAFETY: 模态窗口销毁前调用不会返回。回调只持有共享引用，容许消息重入。
    let result = unsafe {
        DialogBoxParamW(
            GetModuleHandleW(null()),
            DIALOG,
            owner,
            Some(dialog_proc),
            (&editor as *const Editor) as isize,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    if result == -2 {
        return Err(io::Error::other("无法显示完整的网络列表，原设置已保留"));
    }
    if result == IDOK as isize {
        if let Some(next) = editor.result.into_inner() {
            preferences::save(a.id, &next)?;
            control::wake();
        }
    }
    Ok(())
}

fn mark(list: HWND, index: usize, checked: bool) {
    let item = LVITEMW {
        stateMask: LVIS_STATEIMAGEMASK,
        state: if checked { CHECKED } else { UNCHECKED },
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            list,
            LVM_SETITEMSTATE,
            index,
            (&item as *const LVITEMW) as isize,
        );
    }
}

fn checked(list: HWND, index: usize) -> bool {
    unsafe {
        SendMessageW(list, LVM_GETITEMSTATE, index, LVIS_STATEIMAGEMASK as isize) as u32 == CHECKED
    }
}

fn pick(hwnd: HWND, id: i32) {
    unsafe {
        CheckRadioButton(hwnd, LAST, SELECTED, id);
    }
}

fn mode(hwnd: HWND) -> Mode {
    unsafe {
        if IsDlgButtonChecked(hwnd, LAST) != 0 {
            Mode::Last
        } else if IsDlgButtonChecked(hwnd, AUTO) != 0 {
            Mode::Automatic
        } else {
            Mode::Selected
        }
    }
}

fn resize_columns(list: HWND) {
    let mut bounds = RECT::default();
    unsafe {
        GetClientRect(list, &mut bounds);
        let space = (bounds.right - 3).max(0);
        let w = space * 7 / 10;
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, w as isize);
        SendMessageW(list, LVM_SETCOLUMNWIDTH, 1, (space - w) as isize);
    }
}

impl Editor {
    fn initialize(&self, hwnd: HWND) -> bool {
        let list = unsafe { GetDlgItem(hwnd, LIST) };
        if list.is_null() {
            return false;
        }
        let flags =
            LVS_EX_FULLROWSELECT | LVS_EX_CHECKBOXES | LVS_EX_LABELTIP | LVS_EX_DOUBLEBUFFER;
        // 所有指针只传给同步的控件消息。列表复制文本，选择按原始行号映射到配置名。
        unsafe {
            let title = wide(&format!("无线网卡   ·   {}", self.adapter));
            SetDlgItemTextW(hwnd, ADAPTER, title.as_ptr());
            SetWindowTheme(list, w!("Explorer"), null());
            SendMessageW(
                list,
                LVM_SETEXTENDEDLISTVIEWSTYLE,
                flags as usize,
                flags as isize,
            );
            for (idx, title) in ["Wi-Fi 配置名称", "Windows 设置"].iter().enumerate() {
                let mut text = wide(title);
                let column = LVCOLUMNW {
                    mask: LVCF_TEXT | LVCF_WIDTH,
                    cx: 100,
                    pszText: text.as_mut_ptr(),
                    ..Default::default()
                };
                if SendMessageW(
                    list,
                    LVM_INSERTCOLUMNW,
                    idx,
                    (&column as *const LVCOLUMNW) as isize,
                ) == -1
                {
                    return false;
                }
            }
            for (idx, (name, kind)) in self.items.iter().enumerate() {
                let mut text = wide(name);
                let mut item = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: idx as i32,
                    pszText: text.as_mut_ptr(),
                    ..Default::default()
                };
                if SendMessageW(list, LVM_INSERTITEMW, 0, (&item as *const LVITEMW) as isize)
                    != idx as isize
                {
                    return false;
                }
                let mut kind = wide(kind);
                item.pszText = kind.as_mut_ptr();
                item.iSubItem = 1;
                SendMessageW(
                    list,
                    LVM_SETITEMTEXTW,
                    idx,
                    (&item as *const LVITEMW) as isize,
                );
                if self.initial.selected.contains(name) {
                    mark(list, idx, true);
                }
            }
        }
        resize_columns(list);
        pick(
            hwnd,
            match self.initial.mode {
                Mode::Automatic => AUTO,
                Mode::Last => LAST,
                Mode::Selected => SELECTED,
            },
        );
        self.updating.set(false);
        self.update(hwnd);
        true
    }

    fn update(&self, hwnd: HWND) {
        let list = unsafe { GetDlgItem(hwnd, LIST) };
        let total = self.items.len();
        let count = (0..total).filter(|&i| checked(list, i)).count();
        let mode = mode(hwnd);
        let valid = mode != Mode::Selected || count > 0;
        let note = match mode {
            _ if total == 0 => "此网卡还没有已保存的 Wi-Fi。请先在 Windows 中连接网络。",
            Mode::Last => "无法识别上次的网络时等待，不会尝试其他网络。",
            Mode::Automatic => "未能识别上次的网络时，也可尝试其他自动连接的网络。",
            Mode::Selected if count == 0 => "请至少勾选一个网络，或切换重连方式。",
            Mode::Selected => "仅尝试勾选的网络，包含手动连接项。不更改 Windows 的设置。",
        };
        unsafe {
            SetDlgItemTextW(
                hwnd,
                COUNT,
                wide(&format!("已保存 {total} 个网络   ·   已勾选 {count} 个")).as_ptr(),
            );
            SetDlgItemTextW(hwnd, NOTE, wide(note).as_ptr());
            EnableWindow(GetDlgItem(hwnd, IDOK), valid.into());
            EnableWindow(GetDlgItem(hwnd, ALL), (count < total).into());
            EnableWindow(GetDlgItem(hwnd, NONE), (count > 0).into());
        }
    }

    fn read(&self, hwnd: HWND) -> Option<Rules> {
        let list = unsafe { GetDlgItem(hwnd, LIST) };
        let mode = mode(hwnd);
        let selected: Vec<_> = self
            .items
            .iter()
            .enumerate()
            .filter(|(i, _)| checked(list, *i))
            .map(|(_, p)| p.0.clone())
            .collect();
        if mode == Mode::Selected && selected.is_empty() {
            return None;
        }
        Some(Rules { mode, selected })
    }
}

unsafe extern "system" fn dialog_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_INITDIALOG {
        // SAFETY: lp 来自 open 中传入的 Editor，模态调用结束前一直有效。
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, lp);
            if !(&*(lp as *const Editor)).initialize(hwnd) {
                EndDialog(hwnd, -2);
            }
        }
        return 1;
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Editor;
    let Some(editor) = (unsafe { ptr.as_ref() }) else {
        return 0;
    };
    let list = unsafe { GetDlgItem(hwnd, LIST) };
    match msg {
        WM_COMMAND if (wp >> 16) == BN_CLICKED as usize => {
            match (wp & 0xffff) as i32 {
                IDOK => {
                    if let Some(value) = editor.read(hwnd) {
                        *editor.result.borrow_mut() = Some(value);
                        unsafe {
                            EndDialog(hwnd, IDOK as isize);
                        }
                    }
                }
                IDCANCEL => unsafe {
                    EndDialog(hwnd, IDCANCEL as isize);
                },
                LAST | AUTO | SELECTED => editor.update(hwnd),
                ALL | NONE => {
                    editor.updating.set(true);
                    mark(list, usize::MAX, (wp & 0xffff) == ALL as usize);
                    editor.updating.set(false);
                    pick(hwnd, SELECTED);
                    editor.update(hwnd);
                }
                _ => return 0,
            }
            1
        }
        WM_NOTIFY if lp != 0 && wp == LIST as usize && !editor.updating.get() => {
            // SAFETY: 先检查消息头，再按 LVN_ITEMCHANGED 对应的结构读取状态。
            let head = unsafe { &*(lp as *const NMHDR) };
            if head.hwndFrom == list && head.code == LVN_ITEMCHANGED {
                let event = unsafe { &*(lp as *const NMLISTVIEW) };
                if (event.uNewState ^ event.uOldState) & LVIS_STATEIMAGEMASK != 0 {
                    pick(hwnd, SELECTED);
                    editor.update(hwnd);
                }
            }
            0
        }
        WM_SIZE if !editor.updating.get() => {
            resize_columns(list);
            0
        }
        WM_CLOSE => {
            unsafe {
                EndDialog(hwnd, IDCANCEL as isize);
            }
            1
        }
        WM_NCDESTROY => {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            0
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

    fn example(initial: Rules) -> Editor {
        Editor {
            adapter: "WLAN".into(),
            items: vec![
                ("Home 5G".into(), "自动连接"),
                ("工作室 & 访客".into(), "手动连接"),
                ("Studio".into(), "自动连接"),
                ("Guest".into(), "手动连接"),
                ("Mobile Hotspot".into(), "手动连接"),
                ("Wi-Fi 6".into(), "自动连接"),
                ("Coffee".into(), "手动连接"),
            ],
            initial,
            updating: Cell::new(true),
            result: RefCell::new(None),
        }
    }

    #[test]
    fn native_checkboxes_and_multiple_selection_roundtrip() {
        init_controls().unwrap();
        let editor = example(Rules::default());
        unsafe {
            let h = CreateDialogParamW(
                GetModuleHandleW(null()),
                DIALOG,
                null_mut(),
                Some(dialog_proc),
                (&editor as *const Editor) as isize,
            );
            assert!(!h.is_null(), "{}", io::Error::last_os_error());
            let list = GetDlgItem(h, LIST);
            assert_eq!(SendMessageW(list, LVM_GETITEMCOUNT, 0, 0), 7);
            assert_eq!(mode(h), Mode::Automatic);
            SendDlgItemMessageW(h, ALL, BM_CLICK, 0, 0);
            assert_eq!(editor.read(h).unwrap().selected.len(), 7);
            SendDlgItemMessageW(h, NONE, BM_CLICK, 0, 0);
            assert_eq!(IsWindowEnabled(GetDlgItem(h, IDOK)), 0);
            assert!(editor.read(h).is_none());
            SendDlgItemMessageW(h, LAST, BM_CLICK, 0, 0);
            assert_eq!(mode(h), Mode::Last);
            mark(list, 1, true);
            mark(list, 4, true);
            assert_ne!(IsWindowEnabled(GetDlgItem(h, IDOK)), 0);
            let next = editor.read(h).unwrap();
            assert_eq!(next.mode, Mode::Selected);
            assert_eq!(next.selected, ["工作室 & 访客", "Mobile Hotspot"]);
            DestroyWindow(h);
            assert!(editor.result.borrow().is_none());

            let restored = example(next.clone());
            let h = CreateDialogParamW(
                GetModuleHandleW(null()),
                DIALOG,
                null_mut(),
                Some(dialog_proc),
                (&restored as *const Editor) as isize,
            );
            assert!(!h.is_null());
            assert_eq!(restored.read(h).unwrap(), next);
            DestroyWindow(h);
        }
    }

    #[test]
    fn modal_save_and_cancel() {
        unsafe extern "system" fn drive(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            let result = unsafe { dialog_proc(hwnd, msg, wp, lp) };
            if msg == WM_INITDIALOG {
                unsafe {
                    let original = mode(hwnd);
                    mark(GetDlgItem(hwnd, LIST), 0, true);
                    let command = if original == Mode::Last {
                        IDCANCEL
                    } else {
                        IDOK
                    };
                    SendMessageW(hwnd, WM_COMMAND, command as usize, 0);
                }
            }
            result
        }
        init_controls().unwrap();
        for initial in [Mode::Last, Mode::Automatic] {
            let e = example(Rules {
                mode: initial,
                selected: vec![],
            });
            let response = unsafe {
                DialogBoxParamW(
                    GetModuleHandleW(null()),
                    DIALOG,
                    null_mut(),
                    Some(drive),
                    (&e as *const Editor) as isize,
                )
            };
            if initial == Mode::Last {
                assert_eq!(response, IDCANCEL as isize);
                assert!(e.result.into_inner().is_none());
            } else {
                assert_eq!(response, IDOK as isize);
                assert_eq!(
                    e.result.into_inner(),
                    Some(Rules {
                        mode: Mode::Selected,
                        selected: vec!["Home 5G".into()]
                    })
                );
            }
        }
    }
}
