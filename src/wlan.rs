//! Native Wi-Fi / IP Helper 边界。所有 WLAN 服务分配的缓冲区都在本模块释放。
#![allow(non_upper_case_globals)]

use crate::{
    control,
    policy::{Health, State},
};
use std::{
    ffi::c_void,
    io,
    mem::{offset_of, size_of},
    ptr::{self, null, null_mut},
    slice,
    sync::Mutex,
};
use windows_sys::{
    Win32::{
        Foundation::HANDLE,
        Globalization::lstrlenW,
        NetworkManagement::{
            IpHelper::*,
            Ndis::{IF_MAX_STRING_SIZE, NET_LUID_LH},
            WiFi::*,
        },
        Networking::WinSock::*,
    },
    core::GUID,
};

fn check(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn read_name(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Buffer<T>(*mut T);

impl<T> Buffer<T> {
    fn take(code: u32, ptr: *mut T) -> io::Result<Self> {
        check(code)?;
        if ptr.is_null() {
            return Err(io::Error::other("WLAN 服务返回空指针"));
        }
        Ok(Self(ptr))
    }
}

impl<T> Drop for Buffer<T> {
    fn drop(&mut self) {
        // SAFETY: Buffer 只接收 WLAN API 成功返回的独占分配。
        unsafe { WlanFreeMemory(self.0.cast()) }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Id(GUID);
impl PartialEq for Id {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (&self.0, &other.0);
        (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
    }
}
impl Eq for Id {}

impl Id {
    pub fn key(self) -> String {
        let g = self.0;
        let tail = u64::from_be_bytes(g.data4);
        format!(
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            g.data1,
            g.data2,
            g.data3,
            tail >> 48,
            tail & 0xffff_ffff_ffff
        )
    }
}

pub struct Adapter {
    pub id: Id,
    pub name: String,
    pub state: State,
    pub index: u32,
}

mod path;

impl Adapter {
    #[cfg(test)]
    pub fn simulated(state: State) -> Self {
        Self {
            id: Id::default(),
            name: "WLAN".into(),
            state,
            index: 1,
        }
    }

    fn from_info(info: &WLAN_INTERFACE_INFO) -> Self {
        let mut luid = NET_LUID_LH::default();
        let mut index = 0;
        let mut alias = [0u16; IF_MAX_STRING_SIZE as usize + 1];
        // SAFETY: 地址在同步调用期间有效，别名长度以 UTF-16 码元计。
        unsafe {
            if ConvertInterfaceGuidToLuid(&info.InterfaceGuid, &mut luid) == 0 {
                if ConvertInterfaceLuidToIndex(&luid, &mut index) != 0 {
                    index = 0;
                }
                if ConvertInterfaceLuidToAlias(&luid, alias.as_mut_ptr(), alias.len()) != 0 {
                    alias[0] = 0;
                }
            }
        }
        Self {
            id: Id(info.InterfaceGuid),
            name: if alias[0] == 0 {
                read_name(&info.strInterfaceDescription)
            } else {
                read_name(&alias)
            },
            state: match info.isState {
                wlan_interface_state_connected => State::Up,
                wlan_interface_state_disconnected => State::Down,
                wlan_interface_state_not_ready | wlan_interface_state_ad_hoc_network_formed => {
                    State::Off
                }
                _ => State::Busy,
            },
            index,
        }
    }

    pub fn sample(&self, via: Option<&str>) -> (u32, Health) {
        let Some(alias) = via else {
            return path::automatic(self.index);
        };
        // 兼容已有脚本显式指定的检测接口。托盘没有手动选择项。
        let mut index = 0;
        let mut luid = NET_LUID_LH::default();
        unsafe {
            if ConvertInterfaceAliasToLuid(wide(alias).as_ptr(), &mut luid) != 0
                || ConvertInterfaceLuidToIndex(&luid, &mut index) != 0
            {
                return (0, Health::Unknown);
            }
        }
        (index, path::hint(index).unwrap_or(Health::Unknown))
    }
}

pub struct Session(HANDLE);

/// 用同一条决策路径测试掉线和恢复，测试实现只记录请求，不访问真实网卡。
pub trait Network {
    fn profiles(&self, id: Id) -> io::Result<Vec<String>>;
    fn automatic(&self, id: Id, name: &str) -> io::Result<bool>;
    fn enabled(&self, id: Id) -> io::Result<bool>;
    fn current(&self, id: Id) -> io::Result<String>;
    fn sample(&self, a: &Adapter, via: Option<&str>) -> (u32, Health) {
        a.sample(via)
    }
    fn connect(&self, id: Id, name: &str) -> io::Result<bool>;
    fn disconnect_for_test(&self, _id: Id, _expected: &str) -> io::Result<bool> {
        Ok(false)
    }
    fn disconnect_if_lost(
        &self,
        a: &Adapter,
        name: &str,
        via: Option<&str>,
        index: u32,
    ) -> io::Result<bool>;
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: 关闭会撤销通知注册。这一操作只在主线程执行，不持有回调锁。
        unsafe {
            WlanCloseHandle(self.0, null());
        }
    }
}

impl Session {
    pub fn open() -> io::Result<Self> {
        let (mut version, mut handle) = (0, null_mut());
        // SAFETY: 输出参数可写，保留参数为 NULL。
        check(unsafe { WlanOpenHandle(WLAN_API_VERSION_2_0, null(), &mut version, &mut handle) })?;
        Ok(Self(handle))
    }

    pub fn subscribe(&self) -> io::Result<()> {
        // SAFETY: 回调不借用 Session 或栈上的数据，重建连接后仍有效。
        check(unsafe {
            WlanRegisterNotification(
                self.0,
                WLAN_NOTIFICATION_SOURCE_ACM,
                0,
                Some(notify),
                null(),
                null(),
                null_mut(),
            )
        })
    }

    pub fn adapters(&self) -> io::Result<Vec<Adapter>> {
        let mut raw = null_mut();
        let buf = Buffer::take(unsafe { WlanEnumInterfaces(self.0, null(), &mut raw) }, raw)?;
        // SAFETY: 系统按实际条目数分配柔性数组。直接取字段地址，空列表时不解引用首项。
        let items = unsafe {
            let n = (*buf.0).dwNumberOfItems as usize;
            slice::from_raw_parts(
                ptr::addr_of!((*buf.0).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>(),
                n,
            )
        };
        Ok(items.iter().map(Adapter::from_info).collect())
    }

    fn query(&self, id: Id, op: WLAN_INTF_OPCODE) -> io::Result<(Buffer<c_void>, usize)> {
        let (mut raw, mut len) = (null_mut(), 0);
        let buf = Buffer::take(
            unsafe {
                WlanQueryInterface(self.0, &id.0, op, null(), &mut len, &mut raw, null_mut())
            },
            raw,
        )?;
        Ok((buf, len as usize))
    }

    fn number(&self, id: Id, op: WLAN_INTF_OPCODE) -> io::Result<i32> {
        let (buf, size) = self.query(id, op)?;
        if size < size_of::<i32>() {
            return Err(io::Error::other("WLAN 状态长度无效"));
        }
        // SAFETY: 此函数只用于 32 位枚举和 BOOL。
        Ok(unsafe { buf.0.cast::<i32>().read_unaligned() })
    }
}

impl Network for Session {
    fn profiles(&self, id: Id) -> io::Result<Vec<String>> {
        let mut raw = null_mut();
        let buf = Buffer::take(
            unsafe { WlanGetProfileList(self.0, &id.0, null(), &mut raw) },
            raw,
        )?;
        // SAFETY: 这里的实际长度由 dwNumberOfItems 指定，切片不会逃逸出 buf 的生命周期。
        let items = unsafe {
            let n = (*buf.0).dwNumberOfItems as usize;
            slice::from_raw_parts(
                ptr::addr_of!((*buf.0).ProfileInfo).cast::<WLAN_PROFILE_INFO>(),
                n,
            )
        };
        Ok(items
            .iter()
            .map(|p| read_name(&p.strProfileName))
            .filter(|s| !s.is_empty())
            .collect())
    }

    fn automatic(&self, id: Id, name: &str) -> io::Result<bool> {
        let mut raw = null_mut();
        let mut flags = 0; // 不请求 WLAN_PROFILE_GET_PLAINTEXT_KEY，不保存或输出 XML。
        let name = wide(name);
        let buf = Buffer::take(
            unsafe {
                WlanGetProfile(
                    self.0,
                    &id.0,
                    name.as_ptr(),
                    null(),
                    &mut raw,
                    &mut flags,
                    null_mut(),
                )
            },
            raw,
        )?;
        // SAFETY: 系统返回以 NUL 结尾的 UTF-16 配置，长度不含结尾。
        let xml = unsafe { slice::from_raw_parts(buf.0, lstrlenW(buf.0) as usize) };
        Ok(crate::profiles::is_auto(&String::from_utf16_lossy(xml)))
    }

    fn enabled(&self, id: Id) -> io::Result<bool> {
        if self.number(id, wlan_intf_opcode_autoconf_enabled)? == 0 {
            return Ok(false);
        }
        let (buf, size) = self.query(id, wlan_intf_opcode_radio_state)?;
        let offset = offset_of!(WLAN_RADIO_STATE, PhyRadioState);
        if size < offset {
            return Err(io::Error::other("无线电状态长度无效"));
        }
        // SAFETY: 首字段是 DWORD，实际驱动可能仅返回 n 个 PHY，逐项检查缓冲区长度。
        let n = unsafe { buf.0.cast::<u32>().read_unaligned() } as usize;
        if n > (size - offset) / size_of::<WLAN_PHY_RADIO_STATE>() {
            return Err(io::Error::other("无线电数量无效"));
        }
        let radios = unsafe {
            slice::from_raw_parts(buf.0.byte_add(offset).cast::<WLAN_PHY_RADIO_STATE>(), n)
        };
        Ok(radios.iter().any(|r| {
            r.dot11HardwareRadioState != dot11_radio_state_off
                && r.dot11SoftwareRadioState != dot11_radio_state_off
        }))
    }

    /// 外网修复、只重连上次网络、用户确认的实测需要读取当前配置。
    fn current(&self, id: Id) -> io::Result<String> {
        let (buf, len) = self.query(id, wlan_intf_opcode_current_connection)?;
        if len < size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
            return Err(io::Error::other("当前连接信息不完整"));
        }
        // SAFETY: 当前连接操作返回 WLAN_CONNECTION_ATTRIBUTES，已验证长度。
        let data = unsafe { &*buf.0.cast::<WLAN_CONNECTION_ATTRIBUTES>() };
        let name = read_name(&data.strProfileName);
        if data.isState != wlan_interface_state_connected || name.is_empty() {
            return Err(io::Error::other("当前没有可用的连接配置"));
        }
        Ok(name)
    }

    /// 发请求前再次核查，避免抢占 Windows 已发起的连接。
    fn connect(&self, id: Id, profile: &str) -> io::Result<bool> {
        if !self.enabled(id)?
            || self.number(id, wlan_intf_opcode_interface_state)?
                != wlan_interface_state_disconnected
            || control::stopping()
            || crate::tray::paused()
        {
            return Ok(false);
        }
        let name = wide(profile);
        let params = WLAN_CONNECTION_PARAMETERS {
            wlanConnectionMode: wlan_connection_mode_profile,
            strProfile: name.as_ptr(),
            dot11BssType: dot11_BSS_type_infrastructure,
            ..Default::default()
        };
        // SAFETY: 字符串与参数在本次 API 调用结束前一直有效。返回成功仅表示已提交。
        check(unsafe { WlanConnect(self.0, &id.0, &params, null()) })?;
        Ok(true)
    }

    fn disconnect_for_test(&self, id: Id, expected: &str) -> io::Result<bool> {
        if !self.enabled(id)?
            || self.current(id)? != expected
            || control::stopping()
            || crate::tray::paused()
        {
            return Ok(false);
        }
        // SAFETY: 调用方已经确认用户选择、保存的配置和重连范围。只请求断开这一张网卡。
        check(unsafe { WlanDisconnect(self.0, &id.0, null()) })?;
        Ok(true)
    }

    fn disconnect_if_lost(
        &self,
        adapter: &Adapter,
        expected: &str,
        via: Option<&str>,
        index: u32,
    ) -> io::Result<bool> {
        if !self.enabled(adapter.id)?
            || self.current(adapter.id)? != expected
            || adapter.sample(via) != (index, Health::Local)
            || control::stopping()
            || crate::tray::paused()
        {
            return Ok(false);
        }
        // SAFETY: 仅用户启用外网修复且同一配置仍无网络时，针对相应接口操作。
        check(unsafe { WlanDisconnect(self.0, &adapter.id.0, null()) })?;
        Ok(true)
    }
}

// 合并同一张无线网卡短时间内的多次回调。保存配置名及原因码，不保留 SSID、BSSID 和密钥。
#[derive(Default)]
pub struct Notice {
    pub id: Id,
    pub connected: Option<String>,
    pub dropped: Option<(Option<String>, u32)>,
    pub failed: Option<(Option<String>, u32)>,
}

impl Notice {
    pub fn recent(&self) -> Option<&String> {
        self.connected
            .as_ref()
            .or_else(|| self.dropped.as_ref()?.0.as_ref())
    }
}
static NOTICES: Mutex<Vec<Notice>> = Mutex::new(Vec::new());

pub fn reason(code: u32) -> Option<String> {
    if matches!(code, WLAN_REASON_CODE_SUCCESS | WLAN_REASON_CODE_UNKNOWN) {
        return None;
    }
    let mut text = [0u16; 512];
    // SAFETY: WLAN 按 UTF-16 字符数接收缓冲区长度。转换只在守护线程进行。
    if unsafe { WlanReasonCodeToString(code, text.len() as u32, text.as_mut_ptr(), null()) } == 0 {
        let line = read_name(&text);
        let line = line.trim();
        if !line.is_empty() {
            return Some(format!("{line}（0x{code:08X}）"));
        }
    }
    Some(format!("Windows 原因码 0x{code:08X}"))
}

// 只在用户确认的测试期间监听一次断开，不能用普通连接完成事件替代。
static WATCH: Mutex<Option<(Id, bool)>> = Mutex::new(None);
pub struct DisconnectWatch;
impl DisconnectWatch {
    pub fn start(id: Id) -> Self {
        *WATCH.lock().unwrap() = Some((id, false));
        Self
    }
    pub fn seen(&self) -> bool {
        WATCH.lock().unwrap().is_some_and(|v| v.1)
    }
}
impl Drop for DisconnectWatch {
    fn drop(&mut self) {
        *WATCH.lock().unwrap() = None;
    }
}

pub fn take_notices() -> Vec<Notice> {
    std::mem::take(&mut *NOTICES.lock().unwrap_or_else(|e| e.into_inner()))
}

unsafe extern "system" fn notify(raw: *mut L2_NOTIFICATION_DATA, _: *mut c_void) {
    // SAFETY: WLAN 服务在回调期间持有通知及其负载。
    let Some(n) = (unsafe { raw.as_ref() }) else {
        return;
    };
    if n.NotificationSource != WLAN_NOTIFICATION_SOURCE_ACM {
        return;
    }
    match n.NotificationCode as i32 {
        event @ (wlan_notification_acm_disconnected
        | wlan_notification_acm_connection_complete
        | wlan_notification_acm_connection_attempt_fail) => {
            if n.NotificationCode as i32 == wlan_notification_acm_disconnected {
                let mut watch = WATCH.lock().unwrap_or_else(|e| e.into_inner());
                if let Some((id, seen)) = watch.as_mut() {
                    if *id == Id(n.InterfaceGuid) {
                        *seen = true;
                    }
                }
            }
            // Windows 可省略变长 XML 尾部。仅访问长度已检查的固定字段。
            type Data = WLAN_CONNECTION_NOTIFICATION_DATA;
            let data = if !n.pData.is_null() && n.dwDataSize as usize >= offset_of!(Data, dwFlags) {
                let p = n.pData.cast::<Data>();
                let raw_name = unsafe { ptr::addr_of!((*p).strProfileName).read_unaligned() };
                let name = read_name(&raw_name);
                let code = unsafe { ptr::addr_of!((*p).wlanReasonCode).read_unaligned() };
                Some(((!name.is_empty()).then_some(name), code))
            } else {
                None
            };
            let id = Id(n.InterfaceGuid);
            let mut notices = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
            let slot = match notices.iter().position(|item| item.id == id) {
                Some(i) => Some(i),
                None if notices.len() < 32 => {
                    notices.push(Notice {
                        id,
                        ..Notice::default()
                    });
                    Some(notices.len() - 1)
                }
                _ => None,
            };
            if let Some(i) = slot {
                let item = &mut notices[i];
                match event {
                    wlan_notification_acm_disconnected => {
                        item.dropped = Some(data.unwrap_or((None, 0)));
                        item.connected = None;
                    }
                    wlan_notification_acm_connection_complete
                        if data
                            .as_ref()
                            .is_some_and(|d| d.1 == WLAN_REASON_CODE_SUCCESS) =>
                    {
                        item.connected = data.and_then(|d| d.0);
                    }
                    _ => item.failed = Some(data.unwrap_or((None, 0))),
                }
            }
        }
        wlan_notification_acm_interface_arrival
        | wlan_notification_acm_interface_removal
        | wlan_notification_acm_profile_change
        | wlan_notification_acm_profile_name_change
        | wlan_notification_acm_autoconf_enabled
        | wlan_notification_acm_autoconf_disabled
        | wlan_notification_acm_network_available
        | wlan_notification_acm_operational_state_change => {}
        _ => return, // 忽略扫描、信号强度等无关事件
    }
    control::wake();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callbacks_ignore_truncated_payload_and_failed_attempts() {
        type Data = WLAN_CONNECTION_NOTIFICATION_DATA;
        let mut data = Data {
            wlanReasonCode: 1,
            ..Data::default()
        };
        let name = wide("中文网络");
        data.strProfileName[..name.len()].copy_from_slice(&name);
        let mut n = L2_NOTIFICATION_DATA {
            NotificationSource: WLAN_NOTIFICATION_SOURCE_ACM,
            NotificationCode: wlan_notification_acm_connection_complete as u32,
            dwDataSize: size_of::<Data>() as u32,
            pData: ptr::addr_of_mut!(data).cast(),
            ..Default::default()
        };
        // SAFETY: 本测试在栈上模拟 WLAN 回调，所有缓冲区存活至调用结束。
        unsafe {
            notify(&mut n, null_mut());
            let failed = take_notices();
            assert!(failed[0].recent().is_none());
            assert_eq!(failed[0].failed, Some((Some("中文网络".into()), 1)));
            n.NotificationCode = wlan_notification_acm_disconnected as u32;
            n.dwDataSize = 2;
            notify(&mut n, null_mut());
            let short = take_notices();
            assert_eq!(short[0].dropped, Some((None, 0)));
            assert!(short[0].recent().is_none());
            n.dwDataSize = size_of::<Data>() as u32;
            notify(&mut n, null_mut());
            notify(&mut n, null_mut());
            let recent = take_notices();
            assert_eq!(recent.len(), 1);
            assert_eq!(recent[0].recent().unwrap(), "中文网络");
            assert_eq!(recent[0].dropped.as_ref().unwrap().1, 1);
            n.NotificationCode = wlan_notification_acm_connection_attempt_fail as u32;
            notify(&mut n, null_mut());
            let fail = take_notices();
            assert!(fail[0].recent().is_none());
            assert!(fail[0].failed.is_some());
            assert!(reason(WLAN_REASON_CODE_SUCCESS).is_none());
            assert!(reason(WLAN_REASON_CODE_UNKNOWN).is_none());
        }
    }
}
