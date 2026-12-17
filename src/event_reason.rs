//! ACM 未说明断开原因时，仅在本机近期的 8003 事件中查找唯一匹配。
use crate::wlan::Id;
use std::time::{Duration, Instant};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_NO_MORE_ITEMS, GetLastError},
        System::EventLog::*,
    },
    core::w,
};
use xmlparser::{ElementEnd, Reference, Stream, Token, Tokenizer};

struct Handle(EVT_HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: 只包装查询或枚举成功后取得的独占句柄。
        unsafe {
            EvtClose(self.0);
        }
    }
}

// 配置名须按原文比较，包括空格、& 和 Unicode 字符。
fn append_text(mut text: &str, out: &mut String) -> Option<()> {
    while let Some(pos) = text.find('&') {
        out.push_str(&text[..pos]);
        let mut stream = Stream::from(&text[pos..]);
        let Reference::Char(ch) = stream.consume_reference().ok()? else {
            return None;
        };
        out.push(ch);
        text = &text[pos + stream.pos()..];
    }
    out.push_str(text);
    Some(())
}

// 只读取 Event/EventData/Data。ReasonCode 不是 WLAN_REASON_CODE，不做转换。
fn inspect(xml: &str, key: &str, profile: Option<&str>, found: &mut Option<String>) -> Option<()> {
    let names = ["InterfaceGuid", "ProfileName", "Reason"];
    let mut fields = [None, None, None];
    let mut path = Vec::with_capacity(4);
    let mut field = None;
    for token in Tokenizer::from(xml) {
        match token.ok()? {
            Token::ElementStart { local, .. } => {
                if field.is_some() || path.len() >= 16 {
                    return None;
                }
                path.push(local.as_str());
            }
            Token::Attribute { local, value, .. }
                if local.as_str() == "Name" && path == ["Event", "EventData", "Data"] =>
            {
                field = names.iter().position(|n| *n == value.as_str());
                if let Some(i) = field {
                    if fields[i].replace(String::new()).is_some() {
                        return None;
                    }
                }
            }
            Token::Text { text } => {
                if let Some(i) = field {
                    append_text(text.as_str(), fields[i].as_mut()?)?;
                }
            }
            Token::Cdata { text, .. } => {
                if let Some(i) = field {
                    fields[i].as_mut()?.push_str(text.as_str());
                }
            }
            Token::ElementEnd {
                end: ElementEnd::Close(_, name),
                ..
            } => {
                if path.pop()? != name.as_str() {
                    return None;
                }
                field = None;
            }
            Token::ElementEnd {
                end: ElementEnd::Empty,
                ..
            } => {
                path.pop()?;
                field = None;
            }
            _ => {}
        }
    }
    if !path.is_empty() {
        return None;
    }
    let [guid, name, reason] = fields;
    let guid = guid.as_deref()?.trim();
    let guid = guid
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(guid);
    if !guid.eq_ignore_ascii_case(key)
        || profile
            .filter(|p| !p.is_empty())
            .is_some_and(|p| name.as_deref() != Some(p))
    {
        return Some(());
    }
    let reason = reason.as_deref()?.trim();
    if found.is_some() || reason.is_empty() || reason.starts_with("%%") {
        return None;
    }
    *found = Some(reason.to_owned());
    Some(())
}

/// 每次通知至多一次本地查询。限时限量，读取失败或候选不唯一时不猜测。
pub fn recent(id: Id, profile: Option<&str>) -> Option<String> {
    let start = Instant::now();
    // SAFETY: 查询字符串固定，不拼接配置名。查询、枚举、释放均在同一线程。
    let raw = unsafe {
        EvtQuery(
            0,
            w!("Microsoft-Windows-WLAN-AutoConfig/Operational"),
            w!(
                "*[System[Provider[@Name='Microsoft-Windows-WLAN-AutoConfig'] and EventID=8003 and TimeCreated[timediff(@SystemTime) >= 0 and timediff(@SystemTime) <= 5000]]]"
            ),
            EvtQueryChannelPath | EvtQueryReverseDirection,
        )
    };
    if raw == 0 {
        return None;
    }
    let query = Handle(raw);
    let key = id.key();
    let mut found = None;
    let mut buf = Vec::<u16>::new();
    for _ in 0..9 {
        if start.elapsed() > Duration::from_millis(75) {
            return None;
        }
        let (mut event, mut count) = (0, 0);
        // SAFETY: 一次只接收一个句柄。仅在明确枚举结束后采信唯一结果。
        if unsafe { EvtNext(query.0, 1, &mut event, 15, 0, &mut count) } == 0 {
            return if unsafe { GetLastError() } == ERROR_NO_MORE_ITEMS {
                found
            } else {
                None
            };
        }
        if event == 0 {
            return None;
        }
        let event = Handle(event);
        if count != 1 {
            return None;
        }
        buf.resize(16 * 1024, 0);
        let (mut used, mut properties) = (0, 0);
        // SAFETY: 渲染 UTF-16 XML。容量与已写入长度均按字节计算，超出限制则放弃。
        let ok = unsafe {
            EvtRender(
                0,
                event.0,
                EvtRenderEventXml,
                (buf.len() * 2) as u32,
                buf.as_mut_ptr().cast(),
                &mut used,
                &mut properties,
            )
        };
        if ok == 0 || used % 2 != 0 {
            return None;
        }
        let words = buf.get(..used as usize / 2)?;
        let xml = String::from_utf16(words.strip_suffix(&[0]).unwrap_or(words)).ok()?;
        inspect(&xml, &key, profile, &mut found)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: &str = "12345678-1234-5678-90ab-1234567890ab";
    const XML: &str = r#"<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'>
        <System><EventID>8003</EventID></System>
        <EventData>
            <Data Name='ReasonCode'>123</Data>
            <Data Name='InterfaceGuid'>{12345678-1234-5678-90AB-1234567890AB}</Data>
            <Data Name='ProfileName'>A&amp;B&#32;家 </Data>
            <Data Name='Reason'> 无线连接已断开 </Data>
        </EventData></Event>"#;

    #[test]
    fn only_exact_adapter_and_profile_match() {
        let mut found = None;
        inspect(XML, "other", None, &mut found).unwrap();
        inspect(XML, KEY, Some("A&B 家"), &mut found).unwrap();
        assert!(found.is_none());
        inspect(XML, KEY, Some("A&B 家 "), &mut found).unwrap();
        assert_eq!(found.as_deref(), Some("无线连接已断开"));
        assert!(inspect(XML, KEY, Some("A&B 家 "), &mut found).is_none());
    }

    #[test]
    fn no_guess_on_corruption_missing_text_or_ambiguity() {
        let mut found = None;
        assert!(inspect(&XML.replace("无线连接已断开", ""), KEY, None, &mut found).is_none());
        assert!(inspect(&XML.replace("</EventData>", ""), KEY, None, &mut found).is_none());
        inspect(XML, KEY, Some(""), &mut found).unwrap();
        assert!(inspect(&XML.replace("A&amp;B", "X"), KEY, None, &mut found).is_none());
    }
}
