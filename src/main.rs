#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
mod banner;
#[cfg(windows)]
mod check_ui;
#[cfg(windows)]
mod control;
#[cfg(windows)]
mod event_reason;
#[cfg(windows)]
mod guard;
#[cfg(windows)]
mod history;
#[cfg(windows)]
mod history_ui;
#[cfg(any(windows, test))]
mod policy;
#[cfg(windows)]
mod preferences;
#[cfg(any(windows, test))]
mod profiles;
#[cfg(windows)]
mod settings;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;
#[cfg(any(windows, test))]
mod trial;
#[cfg(windows)]
mod wlan;

#[cfg(windows)]
use std::env;
use std::{io, process::ExitCode};

#[cfg(windows)]
const HELP: &str = r#"WiFi Guard 1.5  ·  Windows 10 2004+ / 11

  wifi-guard.exe                    直接在托盘运行，再次打开显示托盘菜单
  wifi-guard.exe start [选项]       后台启动，本次登录有效
  wifi-guard.exe run   [选项]       前台运行并显示状态变化，Ctrl+C 停止
  wifi-guard.exe status             查看守护程序和无线网卡状态
  wifi-guard.exe profiles           列出本机保存的配置名
  wifi-guard.exe startup on|off|status  开启、关闭或查询当前用户登录自启
  wifi-guard.exe stop               停止守护，不主动断开 Wi-Fi

  --adapter "WLAN"                  仅管理指定的无线接口
  --profile "我的 Wi-Fi"            仅重连该已保存配置，允许手动模式的配置
  --last-only                       仅重连上次的已保存网络，无法识别时等待
  --dry-run                         只观察并模拟决策，不操作连接
  --internet                        自动判断外网故障并尝试修复，可能短暂断开 Wi-Fi
  --internet-via "虚拟网卡名"       以该接口判断外网，自动启用 --internet，需配合 --adapter

托盘的“重连网络”可以查看和勾选允许重连的网络，设置按无线网卡保存。
--profile 或 --last-only 优先于已保存的选择。主动断开前请先暂停守护。
启用 --internet 可能需要 Windows 的位置权限。"#;

#[cfg(any(windows, test))]
#[derive(Default, Debug, Clone, PartialEq, Eq)]
struct Options {
    adapter: Option<String>,
    profile: Option<String>,
    last_only: bool,
    via: Option<String>,
    internet: bool,
    dry_run: bool,
    #[cfg(windows)]
    quiet: bool,
    #[cfg(windows)]
    notify_start: bool,
    #[cfg(windows)]
    remember_repair: bool,
}

#[cfg(windows)]
impl Options {
    fn desktop(notify_start: bool) -> Self {
        Self {
            quiet: true,
            notify_start,
            remember_repair: true,
            internet: preferences::repair_enabled(),
            ..Self::default()
        }
    }
}

#[cfg(any(windows, test))]
fn parse(args: &[String]) -> io::Result<Options> {
    let mut opt = Options::default();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--internet" => opt.internet = true,
            "--last-only" => opt.last_only = true,
            "--dry-run" => opt.dry_run = true,
            "--profile" | "--adapter" | "--internet-via" => {
                let value = it
                    .next()
                    .filter(|s| {
                        !s.trim().is_empty()
                            && !s.starts_with("--")
                            && s.encode_utf16().count() <= 255
                    })
                    .ok_or_else(|| {
                        io::Error::other(format!("{flag} 需要 1–255 个 UTF-16 码元的名称"))
                    })?;
                let dest = match flag.as_str() {
                    "--profile" => &mut opt.profile,
                    "--internet-via" => &mut opt.via,
                    _ => &mut opt.adapter,
                };
                if dest.replace(value.clone()).is_some() {
                    return Err(io::Error::other(format!("参数重复 {flag}")));
                }
            }
            _ => return Err(io::Error::other(format!("未知选项 {flag}，请运行 help"))),
        }
    }
    if opt.last_only && opt.profile.is_some() {
        return Err(io::Error::other("--last-only 与 --profile 只能使用一个"));
    }
    if opt.via.is_some() {
        if opt.adapter.is_none() {
            return Err(io::Error::other(
                "--internet-via 需要用 --adapter 指定要守护的无线网卡",
            ));
        }
        opt.internet = true;
    }
    Ok(opt)
}

#[cfg(windows)]
fn execute(args: &[String]) -> io::Result<()> {
    if args.is_empty() {
        if tray::show_existing() {
            return Ok(());
        }
        return guard::run(&Options::desktop(true));
    }
    let (cmd, rest) = args
        .split_first()
        .map_or(("start", &[][..]), |(c, r)| (c.as_str(), r));
    match cmd {
        "login" if rest.is_empty() => {
            // 登录启动时已有实例则静默退出，不弹菜单、提示或重复启动。
            if !control::running()? {
                let result = guard::run(&Options::desktop(false));
                if let Err(e) = result {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e);
                    }
                }
            }
        }
        "startup" => {
            match rest {
                [v] if v == "on" => startup::set(true)?,
                [v] if v == "off" => startup::set(false)?,
                [v] if v == "status" => {}
                _ => {
                    return Err(io::Error::other(
                        "请使用 startup on、startup off 或 startup status",
                    ));
                }
            }
            println!(
                "开机自启动（当前用户登录后）{}",
                if startup::enabled()? {
                    "已开启"
                } else {
                    "已关闭"
                }
            );
        }
        "start" | "run" | "worker" => {
            let mut options = parse(rest)?;
            if cmd == "start" {
                control::start(rest)?;
                println!(
                    "WiFi Guard 已在后台启动{}。使用 wifi-guard.exe stop 停止。",
                    if options.dry_run {
                        "（只观察）"
                    } else {
                        ""
                    }
                );
            } else {
                options.quiet = cmd == "worker";
                guard::run(&options)?;
            }
        }
        "status" => {
            let opt = parse(rest)?;
            if opt.profile.is_some()
                || opt.last_only
                || opt.dry_run
                || (opt.internet && opt.via.is_none())
            {
                return Err(io::Error::other(
                    "status 仅支持 --adapter 和 --internet-via",
                ));
            }
            guard::status(false, &opt)?;
        }
        _ if !rest.is_empty() => return Err(io::Error::other("此命令不支持附加参数")),
        "stop" => {
            control::stop()?;
            println!("WiFi Guard 已停止。");
        }
        "profiles" => guard::status(true, &Options::default())?,
        "help" | "-h" | "--help" => println!("{HELP}"),
        _ => return Err(io::Error::other("未知命令，请运行 wifi-guard.exe help")),
    }
    Ok(())
}

#[cfg(windows)]
fn main() -> ExitCode {
    let args: Vec<_> = env::args().skip(1).collect();
    // 双击时不创建控制台。保留显式命令的重定向和已有终端输出。
    if !args.is_empty() && args[0] != "worker" && args[0] != "login" {
        use windows_sys::Win32::System::Console::*;
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    match execute(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if args.is_empty() {
                if !tray::show_existing() {
                    tray::error(&e.to_string());
                }
            } else {
                eprintln!("WiFi Guard 错误：{e}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    eprintln!("WiFi Guard 需要 Windows 10 2004 或更高版本。");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(args: &[&str]) -> io::Result<Options> {
        parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }
    #[test]
    fn default_has_no_internet_repair() {
        let o = options(&[]).unwrap();
        assert!(!o.internet && !o.dry_run && o.profile.is_none() && o.adapter.is_none());
    }
    #[test]
    fn bridge_requires_an_explicit_wireless_adapter() {
        assert!(options(&["--internet-via", "网桥"]).is_err());
        let opt = options(&["--adapter", "WLAN", "--internet-via", "vEthernet (外部)"]).unwrap();
        assert!(opt.internet);
        assert_eq!(opt.via.as_deref(), Some("vEthernet (外部)"));
    }
    #[test]
    fn options_support_unicode_and_spaces() {
        let o = options(&[
            "--adapter",
            "WLAN 2",
            "--profile",
            "家里 WiFi",
            "--dry-run",
            "--internet",
        ])
        .unwrap();
        assert_eq!(o.profile.as_deref(), Some("家里 WiFi"));
        assert_eq!(o.adapter.as_deref(), Some("WLAN 2"));
        assert!(o.dry_run && o.internet);
    }
    #[test]
    fn bad_or_ambiguous_options_fail() {
        for args in [
            &["--profile"][..],
            &["--profile", ""],
            &["--profile", "--internet"],
            &["--adapter", "A", "--adapter", "B"],
            &["--last-only", "--profile", "Home"],
            &["--wrong"],
        ] {
            assert!(options(args).is_err());
        }
        assert!(options(&["--profile", &"家".repeat(256)]).is_err());
    }
}
