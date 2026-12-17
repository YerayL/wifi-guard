//! 一次掉线或修复对应一条记录。只在状态改变或发出请求时更新，提交不等于成功。
use super::*;
use crate::{event_reason, history, wlan::Notice};

#[derive(Default)]
pub(super) struct Journal {
    pending: Option<Incident>,
}

struct Incident {
    id: u64,
    began: Instant,
    adapter: String,
    count: u32,
    target: Option<String>,
    failure: Option<String>,
    // 主动修复后可能还会收到断开前的状态。必须先确认断开。
    disconnected: bool,
    system_detail: Option<String>,
}

impl Incident {
    fn write(&self, result: &str, note: &str, finished: bool) {
        let mut line = format!("{}  ·  尝试 {} 次", self.adapter, self.count);
        if finished {
            line.push_str(&format!(
                "  ·  用时 {:.1} 秒",
                self.began.elapsed().as_secs_f64()
            ));
        }
        if let Some(name) = &self.target {
            line.push_str(&format!("  ·  最近尝试 {name}"));
        }
        line.push_str("\r\n");
        line.push_str(note);
        if let Some(text) = &self.system_detail {
            line.push_str(&format!("\r\n触发说明  ·  {text}"));
        }
        if let Some(text) = &self.failure {
            line.push_str(&format!("\r\n最近失败说明  ·  {text}"));
        }
        history::update(self.id, result.into(), line)
    }
}

impl Journal {
    pub fn interrupt(&mut self, text: &str) {
        if let Some(item) = self.pending.take() {
            item.write("观察中止", text, true);
        }
    }

    fn start(
        &mut self,
        a: &Adapter,
        network: Option<&str>,
        reason: &str,
        disconnected: bool,
        system_detail: Option<String>,
    ) {
        let note = if disconnected {
            "已检测到断开，等待重连。"
        } else {
            "已请求断开，等待系统确认。"
        };
        let id = history::add(
            network.unwrap_or("未识别").to_owned(),
            reason.to_owned(),
            "等待重连".into(),
            format!("{}  ·  {note}", a.name),
        );
        self.pending = Some(Incident {
            id,
            began: Instant::now(),
            adapter: a.name.clone(),
            count: 0,
            target: None,
            failure: None,
            disconnected,
            system_detail,
        });
    }

    pub fn observe(
        &mut self,
        a: &Adapter,
        t: &Tracker,
        previous: Option<State>,
        event: Option<&Notice>,
        error: Option<&io::Error>,
    ) {
        let dropped = event.and_then(|v| v.dropped.as_ref());
        let connected = event.and_then(|v| v.connected.as_deref());
        let state = t.previous.map_or(a.state, |v| v.0);
        let down = state == State::Down || dropped.is_some();
        let mut changed = false;
        if self.pending.is_none() {
            let original = dropped
                .and_then(|d| d.0.as_deref())
                .or(t.recent.as_deref())
                .or(t.target.as_deref());
            if t.attempt == Attempt::Repair || t.repair_error {
                let explanation =
                    "同一 Wi-Fi 曾经可上网，随后持续至少 60 秒仅有本地连接或无网络，触发外网修复。";
                self.start(a, original, "外网持续中断", false, Some(explanation.into()));
                if t.repair_error {
                    if let Some(item) = self.pending.take() {
                        item.write(
                            "修复失败",
                            &error.map_or_else(
                                || "断开请求未提交。".to_string(),
                                ToString::to_string,
                            ),
                            true,
                        );
                    }
                    return;
                }
                changed = true;
            } else if down {
                let initial = previous.is_none() && dropped.is_none();
                let summary = if initial {
                    "检测时未连接"
                } else if previous == Some(State::Off) && dropped.is_none() {
                    "无线恢复后未连接"
                } else {
                    "Wi-Fi 断开"
                };
                let why = if initial {
                    Some("首次检查时网卡未连接，之前的状态未知。".to_owned())
                } else {
                    dropped.and_then(|(name, code)| {
                        wlan::reason(*code).or_else(|| event_reason::recent(a.id, name.as_deref()))
                    })
                };
                self.start(
                    a,
                    original,
                    summary,
                    true,
                    Some(why.unwrap_or_else(|| "原因未知，Windows 未提供具体说明。".into())),
                );
                changed = true;
            } else {
                return;
            }
        }
        let item = self.pending.as_mut().unwrap();
        // 某些驱动先报告接口状态变化，稍后才提供断开通知和原因。
        if !changed && item.disconnected && item.count == 0 {
            if let Some((name, code)) = dropped {
                if let Some(name) = name {
                    history::name_if_missing(item.id, name);
                }
                if let Some(why) =
                    wlan::reason(*code).or_else(|| event_reason::recent(a.id, name.as_deref()))
                {
                    item.system_detail = Some(why);
                    changed = true;
                }
            }
        }
        if down && !item.disconnected {
            item.disconnected = true;
            changed = true;
        }
        if let Some((network, code)) = event.and_then(|v| v.failed.as_ref()) {
            let desc = wlan::reason(*code).unwrap_or_else(|| "连接尝试失败，具体原因未知。".into());
            item.failure = Some(match network {
                Some(name) => format!("{name}  ·  {desc}"),
                None => desc,
            });
            changed = true;
        }
        if t.attempt == Attempt::Connect || (error.is_some() && t.target.is_some()) {
            if item.count == 0 {
                if let Some(name) = t.target.as_deref() {
                    history::name_if_missing(item.id, name);
                }
            }
            item.count = item.count.saturating_add(1);
            item.target.clone_from(&t.target);
            changed = true;
        }
        if let Some(e) = error {
            item.failure = Some(e.to_string());
            item.write("等待重试", "本轮操作失败，守护程序会继续复查。", false);
            return;
        }
        if state == State::Up && item.disconnected {
            let item = self.pending.take().unwrap();
            if let Some(name) = connected {
                history::name_if_missing(item.id, name);
            }
            let result = if item.count == 0 {
                "系统已恢复"
            } else if connected.is_some() && item.target.as_deref() != connected {
                "已连其他网络"
            } else {
                "连接已恢复"
            };
            let link = connected.map_or_else(
                || "Wi-Fi 已连接，未核实最终配置名".to_owned(),
                |name| format!("已连接 {name}"),
            );
            let health = connection_info(t.observed.unwrap_or(Health::Unknown));
            item.write(result, &format!("{link}。{health}。"), true);
            return;
        }
        if !item.disconnected && item.began.elapsed().as_secs() >= 30 {
            let item = self.pending.take().unwrap();
            item.write(
                "未确认断开",
                "未观察到断开，不能确认外网修复是否完成。",
                true,
            );
            return;
        }
        if state == State::Off {
            item.write(
                "无线不可用",
                "无线开关、网卡或自动配置暂不可用，等待恢复。",
                false,
            );
        } else {
            let (status, msg) = match t.attempt {
                Attempt::Connect => ("重连中", "已提交重连请求，等待系统确认。"),
                Attempt::NoMatch => ("等待重试", "没有符合当前重连规则的已保存网络。"),
                Attempt::NoRecent => ("等待重试", "无法确认上次网络，已跳过其他配置。"),
                Attempt::Repair => ("正在修复", "已请求断开，等待系统确认。"),
                Attempt::Skipped => ("等待重试", "网络状态或设置已变化，本次未提交请求。"),
                _ if changed && item.failure.is_some() => {
                    ("等待重试", "重连尚未成功，将按设置继续尝试。")
                }
                _ if changed => ("等待重连", "已检测到断开，等待自动恢复。"),
                _ => return,
            };
            item.write(status, msg, false);
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.interrupt("守护程序已停止、网卡已移除或无线服务暂不可用，未确认最终结果。");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retry_and_recovery_share_one_record() {
        let mut journal = Journal::default();
        let down = Adapter::simulated(State::Down);
        let up = Adapter::simulated(State::Up);
        let mut t = Tracker {
            previous: Some((State::Down, Health::Unknown)),
            recent: Some("模拟家庭".into()),
            ..Default::default()
        };
        journal.observe(&down, &t, Some(State::Up), None, None);
        let id = journal.pending.as_ref().unwrap().id;
        t.attempt = Attempt::Connect;
        t.target = Some("模拟家庭".into());
        journal.observe(&down, &t, Some(State::Down), None, None);
        let failure = Notice {
            failed: Some((Some("模拟家庭".into()), 0)),
            ..Default::default()
        };
        t.target = Some("模拟办公室".into());
        journal.observe(&down, &t, Some(State::Down), Some(&failure), None);
        let incident = journal.pending.as_ref().unwrap();
        assert_eq!(incident.id, id);
        assert_eq!(incident.count, 2);
        assert!(incident.failure.as_ref().unwrap().contains("原因未知"));
        t.attempt = Attempt::None;
        t.previous = Some((State::Up, Health::Unknown));
        let event = Notice {
            connected: Some("模拟办公室".into()),
            ..Default::default()
        };
        journal.observe(&up, &t, Some(State::Down), Some(&event), None);
        assert!(journal.pending.is_none());
        assert!(history::snapshot().iter().any(|e| e.network == "模拟家庭"
            && e.result == "连接已恢复"
            && e.detail.contains("模拟办公室")
            && e.detail.contains("尝试 2 次")));
    }

    #[test]
    fn unnamed_start_gets_attempt_name_and_is_not_success_before_confirmation() {
        let mut journal = Journal::default();
        let down = Adapter::simulated(State::Down);
        let mut t = Tracker {
            previous: Some((State::Down, Health::Unknown)),
            ..Default::default()
        };
        journal.observe(&down, &t, None, None, None);
        t.target = Some("模拟首次重试".into());
        t.attempt = Attempt::Connect;
        journal.observe(&down, &t, Some(State::Down), None, None);
        assert!(
            history::snapshot()
                .iter()
                .any(|e| e.network == "模拟首次重试"
                    && e.result == "重连中"
                    && e.reason == "检测时未连接")
        );
    }
    #[test]
    fn repair_requires_real_disconnect_and_idle_does_not_log() {
        let mut journal = Journal::default();
        let up = Adapter::simulated(State::Up);
        let mut t = Tracker {
            previous: Some((State::Up, Health::Local)),
            ..Default::default()
        };
        journal.observe(&up, &t, None, None, None);
        assert!(journal.pending.is_none());
        t.attempt = Attempt::Repair;
        journal.observe(&up, &t, Some(State::Up), None, None);
        t.attempt = Attempt::None;
        journal.observe(&up, &t, Some(State::Up), None, None);
        assert!(!journal.pending.as_ref().unwrap().disconnected);
        journal.interrupt("测试结束");
    }
}
