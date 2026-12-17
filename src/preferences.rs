//! 按无线接口保存重连模式和勾选的配置名。外网修复开关独立保存，不绑定接口名称。
use crate::wlan::Id;
use std::{io, ptr::null_mut, sync::Mutex};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
        System::Registry::{
            HKEY_CURRENT_USER, REG_BINARY, REG_DWORD, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD,
            RegGetValueW, RegSetKeyValueW,
        },
    },
    core::{PCWSTR, w},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Mode {
    #[default]
    Automatic = 0,
    Last = 1,
    Selected = 2,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Rules {
    pub mode: Mode,
    pub selected: Vec<String>,
}

const PATH: PCWSTR = w!(r"Software\WiFiGuard\Reconnect");
const APP: PCWSTR = w!(r"Software\WiFiGuard");
const REPAIR: PCWSTR = w!("InternetRepair");
const MAX_BYTES: usize = 1 << 20;
const MAGIC: &[u8; 3] = b"WG\x01";

// 串行化“保存”和真正提交网络操作，防止刚取消勾选的配置被旧快照使用。
static REVISION: Mutex<u64> = Mutex::new(0);

pub fn repair_enabled() -> bool {
    let mut value = 0u32;
    let mut size = 4;
    // 不存在、格式不符或没有读取权限时均关闭主动断开。
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            APP,
            REPAIR,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    code == 0 && size == 4 && value == 1
}

pub fn save_repair(enabled: bool) -> io::Result<()> {
    let value = u32::from(enabled);
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            APP,
            REPAIR,
            REG_DWORD,
            (&value as *const u32).cast(),
            4,
        )
    };
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    if repair_enabled() != enabled {
        return Err(io::Error::other("无法确认外网修复设置"));
    }
    Ok(())
}

pub fn revision() -> u64 {
    *REVISION.lock().unwrap()
}

pub fn if_current(
    expected: Option<u64>,
    action: impl FnOnce() -> io::Result<bool>,
) -> io::Result<bool> {
    let current = REVISION.lock().unwrap();
    if expected.is_some_and(|v| v != *current) {
        return Ok(false);
    }
    action()
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "重连网络设置无效，请重新选择并保存",
    )
}

// FNV-1a 仅用于检测意外损坏，包括重连模式位翻转。
fn checksum(data: &[u8]) -> [u8; 4] {
    data.iter()
        .fold(0x811c9dc5u32, |h, &b| {
            (h ^ u32::from(b)).wrapping_mul(0x01000193)
        })
        .to_le_bytes()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && !name.contains('\0') && name.encode_utf16().count() <= 255
}

fn encode(rules: &Rules) -> io::Result<Vec<u8>> {
    if rules.mode == Mode::Selected && rules.selected.is_empty() {
        return Err(invalid());
    }
    let mut bytes = MAGIC.to_vec();
    bytes.push(rules.mode as u8);
    for name in &rules.selected {
        if !valid_name(name) || bytes.len() + name.len() + 5 > MAX_BYTES {
            return Err(invalid());
        }
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
    }
    bytes.extend_from_slice(&checksum(&bytes));
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> io::Result<Rules> {
    if !(8..=MAX_BYTES).contains(&bytes.len()) || !bytes.starts_with(MAGIC) {
        return Err(invalid());
    }
    let (data, sum) = bytes.split_at(bytes.len() - 4);
    if checksum(data) != sum {
        return Err(invalid());
    }
    let mode = match data[3] {
        0 => Mode::Automatic,
        1 => Mode::Last,
        2 => Mode::Selected,
        _ => return Err(invalid()),
    };
    let names = std::str::from_utf8(&data[4..]).map_err(|_| invalid())?;
    if !names.is_empty() && !names.ends_with('\0') {
        return Err(invalid());
    }
    let mut selected = Vec::new();
    for name in names.split_terminator('\0') {
        if !valid_name(name) {
            return Err(invalid());
        }
        selected.push(name.to_owned());
    }
    if mode == Mode::Selected && selected.is_empty() {
        return Err(invalid());
    }
    Ok(Rules { mode, selected })
}

pub fn load(id: Id) -> io::Result<Rules> {
    let value: Vec<u16> = id.key().encode_utf16().chain([0]).collect();
    let mut size = 0;
    // SAFETY: 第一次只查询长度，不创建键。只有用户从未保存时才使用默认策略。
    match unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PATH,
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            null_mut(),
            &mut size,
        )
    } {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(Rules::default()),
        0 => {}
        err => return Err(io::Error::from_raw_os_error(err as i32)),
    }
    if !(8..=MAX_BYTES).contains(&(size as usize)) {
        return Err(invalid());
    }
    let mut bytes = vec![0u8; size as usize];
    // SAFETY: 传入的字节数等于缓冲区长度，值并发变长时 API 报错。
    let result = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PATH,
            value.as_ptr(),
            RRF_RT_REG_BINARY,
            null_mut(),
            bytes.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    decode(&bytes[..size as usize])
}

pub fn save(id: Id, rules: &Rules) -> io::Result<()> {
    let bytes = encode(rules)?;
    let mut revision = REVISION.lock().unwrap();
    let value: Vec<u16> = id.key().encode_utf16().chain([0]).collect();
    // SAFETY: 两个名称均以 NUL 结尾，写入缓冲区小于 1 MiB，调用期间有效。
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PATH,
            value.as_ptr(),
            REG_BINARY,
            bytes.as_ptr().cast(),
            bytes.len() as u32,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result as i32));
    }
    *revision = revision.wrapping_add(1);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_preserves_names_in_every_mode() {
        assert_eq!(
            decode(&encode(&Rules::default()).unwrap()).unwrap(),
            Rules::default()
        );
        for mode in [Mode::Last, Mode::Selected, Mode::Automatic] {
            let rules = Rules {
                mode,
                selected: vec![" 家 & 办公室 🛜 ".into(), "x,;|\nY".into(), "a".repeat(255)],
            };
            assert_eq!(decode(&encode(&rules).unwrap()).unwrap(), rules);
        }
    }

    #[test]
    fn corrupted_data_never_enables_automatic_fallback() {
        let data = encode(&Rules {
            mode: Mode::Selected,
            selected: vec!["仅此网络".into()],
        })
        .unwrap();
        for i in 0..data.len() {
            assert!(decode(&data[..i]).is_err());
            let mut changed = data.clone();
            changed[i] ^= 2;
            assert!(decode(&changed).is_err());
        }
    }

    #[test]
    fn empty_selection_and_bad_profile_names_are_rejected() {
        for selected in [
            vec![],
            vec![String::new()],
            vec!["a\0b".into()],
            vec!["🛜".repeat(128)],
        ] {
            assert!(
                encode(&Rules {
                    mode: Mode::Selected,
                    selected
                })
                .is_err()
            );
        }
        let mut data = MAGIC.to_vec();
        data.push(Mode::Selected as u8);
        data.extend_from_slice(&checksum(&data));
        assert!(decode(&data).is_err());
    }
}
