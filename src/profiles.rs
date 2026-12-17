//! 只信任本机保存的配置。默认只尝试允许自动连接的基础设施网络。
use xmlparser::{ElementEnd, Token, Tokenizer};

// XML 来自 Windows 的 WLANProfile。仅读取根下两个字段，跳过后续安全配置。
pub fn is_auto(xml: &str) -> bool {
    let mut depth = 0usize;
    let mut field = "";
    let mut ess = false;
    let mut mode = None;
    for token in Tokenizer::from(xml) {
        match token {
            Ok(Token::ElementStart { local, .. }) => {
                if depth == 0 && local.as_str() != "WLANProfile" {
                    return false;
                }
                depth += 1;
                field = if depth == 2 { local.as_str() } else { "" };
                if field == "connectionMode" {
                    if mode.is_some() {
                        return false;
                    }
                    mode = Some(false);
                }
            }
            // WLANProfile 规范中，ESS 配置省略 connectionMode 时默认自动连接。
            Ok(Token::ElementEnd {
                end: ElementEnd::Close(_, local),
                ..
            }) if depth == 1 => {
                return local.as_str() == "WLANProfile" && ess && mode.unwrap_or(true);
            }
            Ok(Token::ElementEnd {
                end: ElementEnd::Close(..) | ElementEnd::Empty,
                ..
            }) => {
                field = "";
                depth = depth.saturating_sub(1);
            }
            Ok(Token::Text { text }) if depth == 2 => match field {
                "connectionType" => ess = text.as_str().trim() == "ESS",
                "connectionMode" => mode = Some(text.as_str().trim() == "auto"),
                _ => {}
            },
            Err(_) => return false,
            _ => {}
        }
    }
    false
}

/// 先试最近的网络，再按 Windows 的偏好顺序轮换；每次只发起一个连接请求。
/// 显式指定的配置即使是手动模式也可重连，但绝不回退到其它配置。
pub fn choose<'a>(
    saved: &'a [String],
    pinned: Option<&str>,
    recent: Option<&str>,
    cursor: &mut usize,
    mut automatic: impl FnMut(&str) -> bool,
) -> Option<&'a str> {
    if let Some(name) = pinned {
        return saved
            .iter()
            .find(|s| s.as_str() == name)
            .map(String::as_str);
    }
    let first = saved.iter().position(|s| Some(s.as_str()) == recent);
    for _ in 0..saved.len() {
        let rank = *cursor % saved.len();
        *cursor = (rank + 1) % saved.len();
        let i = match first {
            Some(i) if rank == 0 => i,
            Some(i) if rank <= i => rank - 1,
            _ => rank,
        };
        if automatic(&saved[i]) {
            return Some(&saved[i]);
        }
    }
    None
}

/// 仅轮换勾选且仍保存在这张网卡上的配置。即使上次网络未勾选，也不能绕过筛选。
/// 用户明确勾选即允许尝试，无需再查询该配置的自动连接标志。
pub fn choose_selected<'a>(
    saved: &'a [String],
    selected: &[String],
    recent: Option<&str>,
    cursor: &mut usize,
) -> Option<&'a str> {
    if selected.is_empty() {
        return None;
    }
    choose(saved, None, recent, cursor, |name| {
        selected.iter().any(|s| s == name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_direct_automatic_ess_is_accepted() {
        let xml = r#"<?xml version="1.0"?><WLANProfile xmlns="test">
            <name>家里 Wi-Fi</name><connectionType>ESS</connectionType>
            <connectionMode>auto</connectionMode></WLANProfile>"#;
        assert!(is_auto(xml));
        assert!(!is_auto(&xml.replace("ESS", "IBSS")));
        assert!(!is_auto(&xml.replace("auto", "manual")));
        assert!(!is_auto(
            &xml.replace("<connectionMode>", "<other><connectionMode>")
        ));
        assert!(!is_auto(""));
    }
    #[test]
    fn exact_profile_is_exclusive() {
        let names = ["普通".into(), "手动".into()];
        assert_eq!(
            choose(&names, Some("手动"), None, &mut 0, |_| false),
            Some("手动")
        );
        assert_eq!(choose(&names, Some("不存在"), None, &mut 0, |_| true), None);
        assert_eq!(choose(&[], None, None, &mut 42, |_| true), None);
    }
    #[test]
    fn ess_defaults_to_auto_only_for_an_omitted_mode() {
        let start = "<WLANProfile><connectionType>ESS</connectionType>";
        assert!(is_auto(&format!("{start}</WLANProfile>")));
        assert!(!is_auto(&format!("{start}<connectionMode/></WLANProfile>")));
        assert!(!is_auto(&format!(
            "{start}<connectionMode>auto</connectionMode>"
        )));
        assert!(!is_auto(start));
    }
    #[test]
    fn recent_first_then_rotate_without_manual_profiles() {
        let names = ["A".into(), "B".into(), "C".into(), "D".into()];
        let mut cursor = 0;
        for expected in ["C", "A", "D", "C", "A"] {
            assert_eq!(
                choose(&names, None, Some("C"), &mut cursor, |p| p != "B"),
                Some(expected)
            );
        }
        assert_eq!(
            choose(&names, None, Some("C"), &mut cursor, |_| false),
            None
        );
        assert_eq!(
            choose(&names[..1], None, Some("C"), &mut cursor, |_| true),
            Some("A")
        );
    }

    #[test]
    fn selected_recent_first_then_system_order_across_retries() {
        let saved = ["家里".into(), "跳过".into(), "手动".into(), "热点📶".into()];
        let selected = ["手动".into(), "热点📶".into(), "家里".into(), "手动".into()];
        let mut cursor = 0;
        for expected in ["热点📶", "家里", "手动", "热点📶", "家里", "手动"] {
            assert_eq!(
                choose_selected(&saved, &selected, Some("热点📶"), &mut cursor),
                Some(expected)
            );
        }
    }

    #[test]
    fn unselected_or_unknown_recent_never_bypasses_selection() {
        let saved = ["Home".into(), "A".into(), "home".into(), "B".into()];
        let selected = ["B".into(), "home".into(), "已删除".into()];
        for recent in [Some("Home"), Some("已删除"), None] {
            let mut cursor = 0;
            for expected in ["home", "B", "home", "B"] {
                assert_eq!(
                    choose_selected(&saved, &selected, recent, &mut cursor),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn empty_or_stale_selection_never_falls_back() {
        let saved = ["A".into(), "B".into()];
        let selected = ["B".into()];
        let mut cursor = usize::MAX;
        assert_eq!(choose_selected(&saved, &[], Some("A"), &mut cursor), None);
        assert_eq!(
            choose_selected(&[], &selected, Some("B"), &mut cursor),
            None
        );
        assert_eq!(
            choose_selected(&saved, &selected, None, &mut cursor),
            Some("B")
        );
        assert_eq!(
            choose_selected(&saved[..1], &selected, Some("B"), &mut cursor),
            None
        );
    }
}
