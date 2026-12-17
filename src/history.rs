//! 本机最近 100 条重连记录。首次查看或产生记录时加载，空闲时没有计时器。
use std::{
    collections::VecDeque,
    io,
    sync::{LazyLock, Mutex, MutexGuard},
};
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

const LIMIT: usize = 100;
const FIELD: usize = 1024;
const DETAIL: usize = 2048;
const MAGIC: &[u8; 4] = b"WGH\x01";
const MAX_BYTES: usize = 8 + LIMIT * (19 + FIELD * 3 + DETAIL + 5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub time: String,
    pub network: String,
    pub reason: String,
    pub result: String,
    pub detail: String,
}

fn now() -> String {
    let mut t = SYSTEMTIME::default();
    // SAFETY: GetLocalTime 只向本次调用持有的 SYSTEMTIME 写入数据。
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

fn bounded(mut value: String, limit: usize) -> String {
    if value.len() > limit {
        let mut end = limit - '…'.len_utf8();
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        value.truncate(end);
        value.push('…');
        value.shrink_to_fit();
    }
    if value.contains('\0') {
        value = value.replace('\0', " ");
    }
    value
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "本机重连记录不完整或格式不兼容")
}

// 校验头和全部 UTF-8 字段，防止截断或单字节损坏被识别为有效历史。
fn checksum(bytes: &[u8]) -> [u8; 4] {
    bytes
        .iter()
        .fold(0x811c9dc5u32, |h, &b| {
            (h ^ u32::from(b)).wrapping_mul(0x01000193)
        })
        .to_le_bytes()
}

fn encode(entries: &VecDeque<Entry>) -> Vec<u8> {
    let mut data = Vec::with_capacity(8 + entries.len() * 160);
    data.extend_from_slice(MAGIC);
    for e in entries {
        for value in [&e.time, &e.network, &e.reason, &e.result, &e.detail] {
            data.extend_from_slice(value.as_bytes());
            data.push(0);
        }
    }
    data.extend_from_slice(&checksum(&data));
    data
}

fn decode(data: &[u8]) -> io::Result<VecDeque<Entry>> {
    if !(8..=MAX_BYTES).contains(&data.len()) || !data.starts_with(MAGIC) {
        return Err(invalid());
    }
    let (body, expected) = data.split_at(data.len() - 4);
    if checksum(body) != expected {
        return Err(invalid());
    }
    let payload = std::str::from_utf8(&body[MAGIC.len()..]).map_err(|_| invalid())?;
    if !payload.is_empty() && !payload.ends_with('\0') {
        return Err(invalid());
    }
    let mut entries = VecDeque::new();
    let mut fields = payload.split_terminator('\0');
    while let Some(time) = fields.next() {
        if entries.len() >= LIMIT || time.len() != 19 || !time.is_ascii() {
            return Err(invalid());
        }
        let mut read = |limit| {
            fields
                .next()
                .filter(|s| s.len() <= limit)
                .map(str::to_owned)
                .ok_or_else(invalid)
        };
        entries.push_back(Entry {
            time: time.to_owned(),
            network: read(FIELD)?,
            reason: read(FIELD)?,
            result: read(FIELD)?,
            detail: read(DETAIL)?,
        });
    }
    Ok(entries)
}

#[cfg(not(test))]
mod storage {
    use super::*;
    use std::ptr::null_mut;
    use windows_sys::{
        Win32::{
            Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND},
            System::Registry::{
                HKEY_CURRENT_USER, REG_BINARY, RRF_RT_REG_BINARY, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
        },
        core::{PCWSTR, w},
    };

    const PATH: PCWSTR = w!(r"Software\WiFiGuard");
    const VALUE: PCWSTR = w!("ReconnectHistory");

    pub fn load() -> io::Result<VecDeque<Entry>> {
        let mut size = 0;
        // SAFETY: 查询长度后只按受限字节数分配，数据增长时 RegGetValueW 会返回错误。
        unsafe {
            match RegGetValueW(
                HKEY_CURRENT_USER,
                PATH,
                VALUE,
                RRF_RT_REG_BINARY,
                null_mut(),
                null_mut(),
                &mut size,
            ) {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => return Ok(VecDeque::new()),
                0 => {}
                err => return Err(io::Error::from_raw_os_error(err as i32)),
            }
            if !(8..=MAX_BYTES).contains(&(size as usize)) {
                return Err(invalid());
            }
            let mut data = vec![0u8; size as usize];
            let code = RegGetValueW(
                HKEY_CURRENT_USER,
                PATH,
                VALUE,
                RRF_RT_REG_BINARY,
                null_mut(),
                data.as_mut_ptr().cast(),
                &mut size,
            );
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code as i32));
            }
            decode(&data[..size as usize])
        }
    }

    pub fn save(data: Option<&[u8]>) -> io::Result<()> {
        // SAFETY: 仅操作当前用户这一项记录，传入的缓冲区有效且小于 1 MiB。
        let code = unsafe {
            if let Some(bytes) = data {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    PATH,
                    VALUE,
                    REG_BINARY,
                    bytes.as_ptr().cast(),
                    bytes.len() as u32,
                )
            } else {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, PATH, VALUE)
            }
        };
        match code {
            0 => Ok(()),
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND if data.is_none() => Ok(()),
            err => Err(io::Error::from_raw_os_error(err as i32)),
        }
    }
}

// 测试二进制不包含真实的历史读写路径。
#[cfg(test)]
mod storage {
    use super::*;
    pub fn load() -> io::Result<VecDeque<Entry>> {
        Ok(VecDeque::new())
    }
    pub fn save(data: Option<&[u8]>) -> io::Result<()> {
        if let Some(bytes) = data {
            decode(bytes)?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct History {
    entries: VecDeque<Entry>,
    // 进程内单调编号，清空后不重置。旧请求的迟到结果不能修改新记录。
    newest: u64,
    revision: u64,
    unreadable: bool,
    write_failed: bool,
}

impl History {
    fn changed(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        // 原值损坏或不能读取时保留它，只有用户主动清空后才恢复写入。
        if !self.unreadable {
            self.write_failed = storage::save(Some(&encode(&self.entries))).is_err();
        }
    }

    fn push(&mut self, e: Entry) -> u64 {
        if self.entries.len() == LIMIT {
            self.entries.pop_back();
        }
        self.newest = self.newest.wrapping_add(1).max(1);
        self.entries.push_front(e);
        self.changed();
        self.newest
    }

    fn update(&mut self, id: u64, result: String, detail: String) {
        if id == 0 || id > self.newest || self.newest - id >= self.entries.len() as u64 {
            return;
        }
        let entry = &mut self.entries[(self.newest - id) as usize];
        let result = bounded(result, FIELD);
        let detail = bounded(detail, DETAIL);
        if entry.result != result || entry.detail != detail {
            entry.result = result;
            entry.detail = detail;
            self.changed();
        }
    }

    fn clear(&mut self) -> io::Result<()> {
        storage::save(None)?;
        self.entries.clear();
        self.unreadable = false;
        self.write_failed = false;
        self.revision = self.revision.wrapping_add(1);
        Ok(())
    }
}

fn history() -> MutexGuard<'static, History> {
    static HISTORY: LazyLock<Mutex<History>> = LazyLock::new(|| {
        let loaded = storage::load();
        Mutex::new(History {
            unreadable: loaded.is_err(),
            entries: loaded.unwrap_or_default(),
            ..History::default()
        })
    });
    HISTORY.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn add(network: String, reason: String, result: String, detail: String) -> u64 {
    let entry = Entry {
        time: now(),
        network: bounded(network, FIELD),
        reason: bounded(reason, FIELD),
        result: bounded(result, FIELD),
        detail: bounded(detail, DETAIL),
    };
    history().push(entry)
}

pub fn update(id: u64, result: String, detail: String) {
    history().update(id, result, detail);
}

// 首次启动时可能还没有配置名。首次实际尝试连接后补全网络列。
pub fn name_if_missing(id: u64, name: &str) {
    let mut h = history();
    if id == 0 || id > h.newest {
        return;
    }
    let index = (h.newest - id) as usize;
    if let Some(e) = h.entries.get_mut(index) {
        if e.network == "未识别" && e.network != name {
            e.network = bounded(name.to_string(), FIELD);
            h.changed();
        }
    }
}

pub fn snapshot() -> Vec<Entry> {
    history().entries.iter().cloned().collect()
}

pub fn clear() -> io::Result<()> {
    history().clear()
}

pub fn revision() -> u64 {
    history().revision
}

pub fn volatile() -> bool {
    let h = history();
    h.unreadable || h.write_failed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: usize) -> Entry {
        Entry {
            time: "2026-01-01 01:02:03".into(),
            network: format!("家 Wi-Fi 📶 {n}"),
            reason: "掉线".into(),
            result: "已提交".into(),
            detail: String::new(),
        }
    }

    #[test]
    fn newest_first_bounded_with_stable_ids_after_clear() {
        let mut h = History::default();
        for i in 1..=101 {
            assert_eq!(h.push(entry(i)), i as u64);
        }
        assert_eq!(h.entries.len(), 100);
        assert_eq!(h.entries.front(), Some(&entry(101)));
        assert_eq!(h.entries.back(), Some(&entry(2)));
        h.update(2, "成功".into(), "耗时 3 秒".into());
        let rev = h.revision;
        h.update(2, "成功".into(), "耗时 3 秒".into());
        h.update(1, "忽略".into(), String::new());
        assert_eq!(h.revision, rev);
        assert_eq!(decode(&encode(&h.entries)).unwrap(), h.entries);
        h.clear().unwrap();
        h.push(entry(102));
        h.update(101, "迟到".into(), String::new());
        assert_eq!(h.entries, VecDeque::from([entry(102)]));
    }

    #[test]
    fn corrupt_and_oversized_history_rejected() {
        let bytes = encode(&VecDeque::from([entry(0)]));
        for i in 0..bytes.len() {
            assert!(decode(&bytes[..i]).is_err());
            let mut bad = bytes.clone();
            bad[i] ^= 1;
            assert!(decode(&bad).is_err());
        }
        let mut e = entry(0);
        e.detail = "a".repeat(DETAIL + 1);
        assert!(decode(&encode(&VecDeque::from([e]))).is_err());
        let too_many: VecDeque<_> = (0..=LIMIT).map(entry).collect();
        assert!(decode(&encode(&too_many)).is_err());
        let text = bounded("网络📶\0".repeat(500), FIELD);
        assert!(text.ends_with('…') && text.len() <= FIELD && !text.contains('\0'));
    }
}
