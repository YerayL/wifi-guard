# WiFi Guard

Windows 上的轻量 Wi-Fi 断线重连工具。使用 Rust 和系统原生 WLAN 接口，单个 EXE 在托盘运行。

**[下载最新的 Windows x64 单文件](https://github.com/YerayL/wifi-guard/releases/latest/download/wifi-guard.exe)** · [版本说明与校验文件](https://github.com/YerayL/wifi-guard/releases/latest)

![WiFi Guard 启动提示](assets/startup.png)

## 快速开始

**只需要一个 `wifi-guard.exe`。** 双击后右下角会显示约 3.5 秒的启动提示，随后在 Windows 通知区域守护。点击提示可提前关闭。登录自启时保持安静。支持 Windows 10 2004 及以上版本和 Windows 11 x64。图标与运行库已经内嵌，无须安装 Rust、复制图标或运行脚本。

点击任务栏右下角的盾牌，即可打开菜单。再次双击 EXE 会唤回已有的检查窗口或打开菜单。如果图标被 Windows 折叠，请在托盘的 **∧** 里查找。蓝盾代表程序启动，绿盾表示已连接，橙盾表示恢复中或正在确认外网，灰盾表示暂停或无线不可用。悬停可查看具体状态。

| 托盘操作 | 效果 |
| --- | --- |
| 暂停守护 / 恢复守护 | 暂停自动操作，保留已有网络连接。准备手动断开并保持离线时先暂停 |
| 立即检查 | 打开检查窗口，显示时间、联网状态、重连范围及本次操作。可点“测试功能”验证自动重连。暂停时只读检查，正常守护时遵守原有重试间隔 |
| 重连记录… | 查看最近 100 次断线、触发原因、尝试次数和恢复结果，支持查看详情及清空 |
| 重连网络… | 查看已保存的网络，设置是否尝试其他网络，或勾选允许重连的网络 |
| 外网修复（自动识别） | 可选。开启后自动识别接口，持续失去外网时才尝试主动修复 |
| 开机自启动（登录后） | 勾选后当前用户登录 Windows 时自动在托盘运行，再点一次即可关闭 |
| 退出 WiFi Guard | 移除托盘图标，停止守护，保留已有连接 |

## 查看重连记录

在托盘菜单中点击 **重连记录…**，选中一行查看详情。记录按发生时间倒序排列。窗口打开时会自动更新，关闭窗口后不会再刷新列表。

- 一次断线对应一条记录。程序将连续重试合并在一起，显示最近尝试的网络、尝试次数、失败说明及最终结果。仅提交重连请求时显示“重连中”，确认 Wi-Fi 已连接后才记录恢复。
- 触发原因区分 Wi-Fi 断开、检测时未连接、外网持续中断和手动重连测试。Windows 自行恢复时会单独标注。普通检查和外网中断模拟不会产生掉线记录。
- 当 Windows 无线通知未提供具体原因时，程序会尝试匹配本机 WLAN 自动配置日志中最近 5 秒的断开事件。缺少信息或存在歧义时显示原因未知。系统报告的断开说明和之后的连接失败说明分开显示。
- 记录仅从启用此版本后开始积累，最多保留 100 条，退出后仍在。网络配置名、时间和状态保存在当前用户的 `HKEY_CURRENT_USER\Software\WiFiGuard` 下的 `ReconnectHistory`，不会上传或记录密码。若本机无法保存，窗口会提示本次运行仅使用内存。
- **清空记录…** 需要二次确认。清空只影响本程序的历史，不改变 Wi-Fi 配置、重连范围或 Windows 的系统日志。

## 测试自动重连

打开托盘菜单，选择 **立即检查 → 测试功能**。检查窗口打开时仍能使用托盘菜单。仅打开测试窗口不会断开网络。

| 测试 | 实际行为 |
| --- | --- |
| 断开 Wi-Fi 并测试 | **会真实断开当前 Wi-Fi 一次**，下载、通话、远程桌面可能中断。程序使用正常重试策略，最多观察 45 秒，分别报告是否连回原 Wi-Fi 和 Windows 是否确认外网已恢复。 |
| 模拟外网中断 | 使用内存中的模拟网卡和加速时钟，验证持续失去外网 60 秒时的修复和重连逻辑。不改变实际连接、系统路由或外网修复开关。 |

实测仅针对已连接、已保存且允许重连的网络。有多张已连接的无线网卡时可以指定测试对象。暂停、只观察、无法核实配置或当前网络不在允许范围内时不主动断开。部分电脑需要 Windows 位置权限才能核实 Wi-Fi 配置名。

程序必须先观察到断开，再确认重新连回原网络。结果会说明 Windows 是否自行恢复、守护程序是否提交重连请求。切换到其他网络、超时或无法核实配置都会单独提示。实测期间仅尝试原 Wi-Fi。关闭窗口或测试结束后恢复原有守护规则，超时后仍会继续守护。

## 设置允许重连的网络

点击托盘盾牌，选择 **重连网络…**。如果有多张无线网卡，先选网卡。窗口会显示该网卡在 Windows 中已保存的 Wi-Fi 配置名及其连接模式。这里显示已保存的配置，网络暂时不在附近也会列出。

| 选择 | 掉线后 WiFi Guard 会做什么 |
| --- | --- |
| 只重连上次的 Wi-Fi | 持续尝试上次连接的已保存网络。无法识别或配置被删除时等待，不改连其他网络 |
| 优先上次的 Wi-Fi，失败后尝试其他自动连接的网络（默认） | 仅尝试允许自动连接的配置。未收到原网络名或首次尝试失败时，按 Windows 偏好顺序轮换其他符合条件的网络 |
| 仅重连下方勾选的网络 | 只尝试勾选且仍已保存的网络。上次的网络也必须在名单里才会优先重连。勾选表示允许程序重连该网络，包括手动连接项 |

直接勾选复选框会切换到第三种模式。可用 **全选** 和 **清空** 批量操作，至少选一个网络才能保存该模式。切回前两种模式会保留复选框的选择，只有第三种模式按这份名单执行。所有选中的网络都失效时，程序会等待，不扩大范围。外网修复也会跳过名单外的网络。

**保存** 后立即生效，下次启动自动沿用。**取消** 或关闭窗口则放弃修改。程序将重连方式和勾选的配置名按网卡保存在当前用户的 `HKEY_CURRENT_USER\Software\WiFiGuard\Reconnect`，不会保存明文密码，也不会创建额外的配置文件。暂停仅在本次运行有效。普通双击和登录启动会记住托盘中选择的外网修复开关，保存在 `HKEY_CURRENT_USER\Software\WiFiGuard` 下的 `InternetRepair`。

**名单只约束 WiFi Guard。** 保存设置不会主动断开当前连接，也不会更改 Windows 自身的自动选网规则。若还希望 Windows 不自动连接某个网络，可在 Windows 的“管理已知网络”中关闭该网络的自动连接。关闭无线开关或禁用网卡后，程序不会主动打开它。开启“只重连上次的 Wi-Fi”时，程序还会尝试读取当前配置名，Windows 可能要求位置权限。得不到名称时仍可依靠掉线通知。

## 选择连接目标

以下为可选命令。在 EXE 所在目录打开 PowerShell，每个 Windows 登录会话只允许一个实例。切换启动参数前，先从托盘退出。

```powershell
.\wifi-guard.exe status | Out-Host
.\wifi-guard.exe profiles | Out-Host
.\wifi-guard.exe run --dry-run | Out-Host
```

`profiles` 只显示配置名和连接模式。`run --dry-run` 在前台观察和模拟决策，按 Ctrl+C 结束。若要固定网络，将下面的示例名替换成列表中完全相同的配置名。

```powershell
.\wifi-guard.exe start --adapter "WLAN" --profile "我的 Wi-Fi"
```

- `--adapter` 限定无线网卡，省略时分别管理各网卡。
- `--last-only` 等同于选择“只重连上次的 Wi-Fi”，不与 `--profile` 同时使用。
- `--profile` 只在掉线时尝试该已保存配置，即使其连接模式为手动。没有匹配时等待，不会改连其他配置，也不会强制切走健康的连接。
- `--last-only` 和 `--profile` 优先于托盘保存的设置，本次运行期间锁定重连目标。直接双击 EXE 将继续使用保存的设置。
- `run` 在前台显示状态变化和失败原因。`start` 在后台运行，不写日志文件。`stop` 请求退出。`help` 列出选项。

## Wi-Fi 仍连接，但失去了外网

打开即可自动守护 Wi-Fi。掉线重连和联网状态识别默认生效，无需指定网卡或接口名。程序分别判断每张无线网卡，通常可以直接使用 Windows 的联网提示。在网桥或虚拟交换机环境下，程序按需核对[接口层级](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getifstacktable)与 [IPv4 / IPv6 默认路由](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getipforwardtable2)。缺少层级信息时，只将共用有效硬件地址且带默认路由的活动虚拟接口作为候选。多条关联路径并存时，只采信可追溯到该无线网卡的肯定联网提示，不依据模糊的失网信号主动断开。

**外网修复默认关闭。** 如果 Wi-Fi 保持连接却经常无法上网，可在托盘勾选 **外网修复（自动识别）**。主动修复可能短暂中断局域网、远程桌面或下载。开启一次后，双击和登录启动会自动沿用选择。命令行 `start` 与 `run` 仅按启动参数决定是否启用外网修复，适合临时测试。

```powershell
.\wifi-guard.exe status | Out-Host
.\wifi-guard.exe run --dry-run --internet | Out-Host
```

判断依据来自 Windows 的[接口联网提示](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getnetworkconnectivityhintforinterface)及路由信息，程序不发送额外的 Ping、DNS 或 HTTP 探测。只有同一配置、同一接口此前能正常上网，随后系统连续至少 60 秒报告仅本地或无网络，且取得至少 3 次相隔 15 秒以上的有效样本，才会复核并尝试断开重连。一次持续故障只主动断开一次，两次主动修复至少间隔 10 分钟。

Windows 联网提示可能滞后或误判。状态未知、系统指示需要网页登录、启动后从未正常联网，或无法确认当前配置时，程序跳过主动断开，普通掉线重连仍可用。部分 Windows 11 版本会要求[位置权限](https://learn.microsoft.com/en-us/windows/win32/nativewifi/wi-fi-access-location-changes)以核实当前配置。默认日常守护在外网修复关闭时不查询当前配置名。用户确认真实测试后会核对配置名。路由器或运营商故障、密码失效和网页登录问题需要另外处理。

## 资源与恢复机制

- 单个 EXE 为 534 KiB。托盘使用原生 Windows 通知区域接口，消息线程在空闲时阻塞等待。设置窗口打开时，后台守护仍可按原设置处理网络事件。

- 主线程通过 Windows 事件阻塞等待，订阅 WLAN 自动配置模块通知。健康连接默认每 120 秒兜底复查一次，启用外网修复时通常为 30 秒。订阅失败时每 10 秒复查。无线服务不可用时逐步延长重试间隔，恢复后重新打开会话。
- 检测到断开后先等 2 秒让系统自愈。之后的尝试间隔为 4、8、16、32、60 秒，最长 60 秒。关联或认证期间暂停提交请求。每次调用 [WlanConnect](https://learn.microsoft.com/en-us/windows/win32/api/wlanapi/nf-wlanapi-wlanconnect) 前复查网卡状态，提交后以实际连接状态确认是否成功。
- 直接调用系统 API，无常驻 PowerShell、netsh、浏览器或异步运行时。程序不请求明文密钥，也不把配置 XML 落盘。单文件版本已静态链接 C 运行库。

## 登录启动与移除

将 EXE 放在固定目录，点击托盘中的 **开机自启动（登录后）**。程序只管理当前用户的 [Windows 登录启动项](https://learn.microsoft.com/en-us/windows/win32/setupapi/run-and-runonce-registry-keys) `HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run\WiFiGuard`。启动命令带 `login` 参数，静默启动或在已有实例时直接退出。首次使用的电脑默认不会自动注册，勾选后生效。

```powershell
.\wifi-guard.exe startup status | Out-Host
.\wifi-guard.exe startup on | Out-Host
.\wifi-guard.exe startup off | Out-Host
```

移动或删除 EXE 前先取消勾选，再退出程序。移动后从新目录启动并重新勾选。若曾手工创建启动文件夹快捷方式，请只保留一种启动方式。如果在任务管理器中禁用了该启动项，请在 Windows 启动应用设置中检查许可。

## 从 Rust 源码构建

使用 Windows x64、Rust 1.85+ MSVC 工具链、具备 C++ 组件的 Visual Studio Build Tools 与 Windows SDK。构建时通过 rc.exe 嵌入图标和清单。本次发布使用 Rust 1.100.1。源码包已带 ICO，编译不需要 Python。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
$env:RUSTFLAGS = "-C target-feature=+crt-static"
cargo build --release --locked
```

生成文件为 `target\release\wifi-guard.exe`。测试使用模拟网卡验证断线、重试、恢复与外网修复，不主动断开实际网络。使用交互式 Windows 桌面时，可运行 `cargo test --release --locked -- --include-ignored --test-threads=1` 额外验证 Explorer 托盘图标、启动提示的出现与消失、检查窗口的激活、测试进度、超时和关闭，以及重连记录列表的选择与刷新。自动化测试不会触发真实断网。
