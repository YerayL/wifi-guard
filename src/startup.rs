//! 登录启动仅管理当前用户、当前 EXE 的一条 Run 记录，绝不改写系统的启动许可。
use std::{env, io, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            HKEY_CURRENT_USER, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
            RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
        },
    },
    core::{PCWSTR, w},
};

const RUN: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const APPROVAL: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run");
const NAME: PCWSTR = w!("WiFiGuard");
const MAX_COMMAND: usize = 260;

fn command(path: &Path) -> io::Result<Vec<u16>> {
    let mut value = vec![b'"' as u16];
    value.extend(path.as_os_str().encode_wide());
    if !path.is_absolute() || value[1..].iter().any(|&c| c == 0 || c == b'"' as u16) {
        return Err(io::Error::other("程序路径无效，无法注册开机自启动"));
    }
    value.extend("\" login".encode_utf16());
    if value.len() > MAX_COMMAND {
        return Err(io::Error::other(
            "启动命令超过 260 个字符，请将程序移到较短的路径",
        ));
    }
    value.push(0);
    Ok(value)
}

fn read(path: PCWSTR, kind: u32) -> io::Result<Option<Vec<u16>>> {
    let mut buf = vec![0u16; MAX_COMMAND + 1];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: 路径为常量宽字符串，长度按字节传递。类型错误或超长均拒绝修改。
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            NAME,
            kind | RRF_NOEXPAND,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    match code {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
        ERROR_SUCCESS if bytes % 2 == 0 => {
            buf.truncate(bytes as usize / 2);
            Ok(Some(buf))
        }
        ERROR_SUCCESS => Err(io::Error::other("启动项格式异常，已保留原值")),
        _ => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn ours(current: Option<&[u16]>, expected: &[u16]) -> io::Result<bool> {
    match current {
        None => Ok(false),
        Some(value) if value == expected => Ok(true),
        _ => Err(io::Error::other(
            "已存在指向其他程序或路径的 WiFiGuard 启动项，未修改",
        )),
    }
}

// StartupApproved 格式未公开保证。仅接受无记录或已知的启用状态。
fn approved(value: Option<&[u16]>) -> bool {
    matches!(value, None | Some([2 | 6, 0, _, _, _, _]))
}

pub fn enabled() -> io::Result<bool> {
    let expected = command(&env::current_exe()?)?;
    Ok(ours(read(RUN, RRF_RT_REG_SZ)?.as_deref(), &expected)?
        && approved(read(APPROVAL, RRF_RT_REG_BINARY)?.as_deref()))
}

pub fn set(enable: bool) -> io::Result<()> {
    let expected = command(&env::current_exe()?)?;
    let exists = ours(read(RUN, RRF_RT_REG_SZ)?.as_deref(), &expected)?;
    if enable && !approved(read(APPROVAL, RRF_RT_REG_BINARY)?.as_deref()) {
        return Err(io::Error::other(
            "Windows 未允许此启动项，请在任务管理器的“启动应用”中检查 WiFi Guard",
        ));
    }
    if exists == enable {
        return Ok(());
    }
    // SAFETY: 仅在不存在时新增，删除前已比对完整命令；写入长度含终止符。
    let code = unsafe {
        if enable {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                REG_SZ,
                expected.as_ptr().cast(),
                (expected.len() * 2) as u32,
            )
        } else {
            RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME)
        }
    };
    if code != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    if ours(read(RUN, RRF_RT_REG_SZ)?.as_deref(), &expected)? != enable
        || (enable && !approved(read(APPROVAL, RRF_RT_REG_BINARY)?.as_deref()))
    {
        return Err(io::Error::other(
            "开机自启动设置未生效，请检查 Windows 启动应用设置",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_unicode_paths_and_never_adopts_foreign_commands() {
        let expected = command(Path::new(r"C:\我的 目录\wifi-guard.exe")).unwrap();
        assert_eq!(
            String::from_utf16(&expected).unwrap(),
            "\"C:\\我的 目录\\wifi-guard.exe\" login\0"
        );
        assert!(!ours(None, &expected).unwrap());
        assert!(ours(Some(&expected), &expected).unwrap());
        let different = command(Path::new(r"D:\我的 目录\wifi-guard.exe")).unwrap();
        assert!(ours(Some(&different), &expected).is_err());
        assert!(ours(Some(&expected[..expected.len() - 1]), &expected).is_err());
    }

    #[test]
    fn command_limit_is_measured_in_utf16_units_with_arguments() {
        for bad in ["relative.exe", "C:\\bad\"name.exe", "C:\\bad\0name.exe"] {
            assert!(command(Path::new(bad)).is_err());
        }
        let limit = format!(r"C:\{}x.exe", "🛜".repeat(122));
        assert_eq!(command(Path::new(&limit)).unwrap().len(), MAX_COMMAND + 1);
        assert!(command(Path::new(&format!("{limit}1"))).is_err());
    }

    #[test]
    fn disabled_or_unknown_system_approvals_are_not_overridden() {
        assert!(approved(None));
        for v in [2, 6] {
            assert!(approved(Some(&[v, 0, 0, 0, 0, 0])));
        }
        for v in [0, 3, 7, 255] {
            assert!(!approved(Some(&[v, 0, 0, 0, 0, 0])));
        }
        assert!(!approved(Some(&[2])));
    }
}
