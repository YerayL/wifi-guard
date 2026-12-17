//! 确认后的实测只主动断开一次，重连由平时的 Tracker 和重试计时器完成。
use super::*;
use crate::history;
use crate::trial::{Outcome, Trial};
use wlan::DisconnectWatch;

pub(super) struct Live {
    pub ticket: usize,
    pub id: Id,
    pub options: Options,
    trial: Trial,
    watch: DisconnectWatch,
    started: Instant,
    revision: u64,
    submitted: bool,
    dropped: bool,
    log_id: Option<u64>,
    attempts: u32,
    last_error: Option<String>,
}

fn permitted(s: &impl Network, a: &Adapter, opt: &Options, t: &Tracker) -> io::Result<String> {
    if opt.dry_run || tray::paused() {
        return Err(io::Error::other("请先恢复守护并退出只观察模式。"));
    }
    if a.state != State::Up || !s.enabled(a.id)? {
        return Err(io::Error::other("请先连接 Wi-Fi，再开始测试。"));
    }
    let name = s.current(a.id).map_err(|err| {
        io::Error::other(format!(
            "无法确认当前 Wi-Fi，请检查 Windows 的位置权限。{err}"
        ))
    })?;
    if !s.profiles(a.id)?.contains(&name) {
        return Err(io::Error::other("当前 Wi-Fi 未保存，无法确保重连。"));
    }
    let allowed = if let Some(p) = &opt.profile {
        p == &name
    } else if t.last_only(opt) {
        true
    } else if t.rules.mode == Mode::Selected {
        t.rules.selected.contains(&name)
    } else {
        s.automatic(a.id, &name)?
    };
    if !allowed {
        return Err(io::Error::other(
            "当前网络不在允许重连的范围内，请检查“重连网络”设置。",
        ));
    }
    Ok(name)
}

impl Live {
    pub fn start(
        ticket: usize,
        id: Id,
        s: &impl Network,
        adapters: &[Adapter],
        opt: &Options,
    ) -> io::Result<Self> {
        let a = adapters
            .iter()
            .find(|a| a.id == id)
            .ok_or_else(|| io::Error::other("所选无线网卡已不可用。"))?;
        let revision = preferences::revision();
        let mut t = Tracker::default();
        t.sync_rules(id, opt)?;
        let name = permitted(s, a, opt, &t)?;
        let had_internet = s.sample(a, opt.via.as_deref()).1 == Health::Internet;
        let started = Instant::now();
        let watch = DisconnectWatch::start(id);
        let sent = preferences::if_current(Some(revision), || {
            if !check_ui::active(ticket) {
                return Ok(false);
            }
            s.disconnect_for_test(id, &name)
        })?;
        if !sent {
            return Err(io::Error::other("网络或守护状态已改变，已取消操作。"));
        }
        let options = Options {
            profile: Some(name.clone()),
            last_only: false,
            internet: false,
            ..opt.clone()
        };
        let log_id = history::add(
            name.clone(),
            "手动重连测试".into(),
            "测试中".into(),
            format!("{}  ·  已请求断开一次，等待 Windows 确认。", a.name),
        );
        Ok(Self {
            ticket,
            id,
            options,
            trial: Trial::new(name, started, had_internet),
            watch,
            started,
            revision,
            submitted: false,
            dropped: false,
            log_id: Some(log_id),
            attempts: 0,
            last_error: None,
        })
    }
    pub fn valid(&self, adapters: &[Adapter]) -> bool {
        self.revision == preferences::revision()
            && adapters.iter().any(|a| a.id == self.id)
            && check_ui::active(self.ticket)
    }
    pub fn update(
        &mut self,
        s: &impl Network,
        a: &Adapter,
        t: &Tracker,
        notice: Option<&wlan::Notice>,
        error: Option<&io::Error>,
    ) -> bool {
        let current = if a.state == State::Up {
            s.current(a.id).ok()
        } else {
            None
        };
        let now = Instant::now();
        self.submitted |= t.attempt == Attempt::Connect;
        if t.attempt == Attempt::Connect || (error.is_some() && t.target.is_some()) {
            self.attempts += 1;
        }
        if let Some((_, code)) = notice.and_then(|n| n.failed.as_ref()) {
            self.last_error =
                Some(wlan::reason(*code).unwrap_or_else(|| "Windows 未提供具体原因。".into()));
        }
        if let Some(err) = error {
            self.last_error = Some(err.to_string());
        }
        self.dropped |= self.watch.seen() || a.state == State::Down;
        let state = self.trial.observe(
            a.state,
            current.as_deref(),
            t.observed.unwrap_or(Health::Unknown),
            self.dropped,
            now,
        );
        let elapsed = now.duration_since(self.started).as_secs();
        let action = if self.submitted {
            "守护程序已提交重连请求。"
        } else {
            "守护程序未提交重连请求。"
        };
        let (icon, title, status) = match state {
            Outcome::Waiting => {
                let progress = if !self.dropped {
                    "已请求断开，等待系统确认。"
                } else if a.state == State::Up
                    && current.as_deref() == Some(self.trial.name.as_str())
                {
                    "已连回原 Wi-Fi，等待外网状态更新。"
                } else if a.state == State::Up {
                    "已重新连接，正在核实网络。"
                } else if self.submitted {
                    "已提交重连请求，等待系统确认。"
                } else {
                    "已检测到断开，等待自动重连。"
                };
                check_ui::progress(
                    self.ticket,
                    Report {
                        icon: Icon::Retry,
                        title: "正在测试自动重连",
                        body: format!(
                            "{}  ·  已用 {elapsed} 秒，最多等待 45 秒\r\n\r\n{progress}\r\n\r\n关闭窗口后仍会按原设置守护。",
                            a.name
                        ),
                    },
                );
                return false;
            }
            Outcome::Recovered => (
                Icon::Online,
                "Wi-Fi 已重连",
                "已确认断开并连回原 Wi-Fi，Windows 显示可上网。",
            ),
            Outcome::LinkOnly => (
                Icon::Online,
                "Wi-Fi 已重连",
                "已确认连回原 Wi-Fi，暂时无法确认外网是否恢复。",
            ),
            Outcome::WrongNetwork => (
                Icon::Paused,
                "已连接其他网络",
                "当前连接与原网络不同，未验证原网络重连。",
            ),
            Outcome::NotVerified => (
                Icon::Paused,
                "无法确认测试结果",
                "未能确认断开记录或当前配置。请检查无线状态及位置权限。",
            ),
            Outcome::Timeout => (
                Icon::Retry,
                "重连超时",
                "45 秒内没有恢复连接。程序会继续按原设置守护。",
            ),
        };
        let action = if !self.submitted && matches!(state, Outcome::Recovered | Outcome::LinkOnly) {
            "Windows 已自行恢复连接。"
        } else {
            action
        };
        let mut detail = format!(
            "{}  ·  尝试 {} 次  ·  用时 {:.1} 秒\r\n{status}{action}",
            a.name,
            self.attempts,
            now.duration_since(self.started).as_secs_f64()
        );
        if let Some(fail) = &self.last_error {
            detail.push_str(&format!("\r\n最近失败说明  ·  {fail}"));
        }
        if let Some(log_id) = self.log_id.take() {
            history::update(log_id, title.into(), detail);
        }
        check_ui::finish(
            self.ticket,
            Report {
                icon,
                title,
                body: format!(
                    "{}  ·  用时 {elapsed} 秒\r\n\r\n{status}\r\n\r\n{action}",
                    a.name
                ),
            },
        );
        true
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        if let Some(id) = self.log_id.take() {
            history::update(
                id,
                "测试中止".into(),
                "测试结束前停止了观察，未确认最终结果。".into(),
            );
        }
    }
}
pub fn stop(live: &mut Option<Live>, message: &str) {
    if let Some(mut test) = live.take() {
        if let Some(id) = test.log_id.take() {
            history::update(id, "测试中止".into(), message.into());
        }
        check_ui::finish(
            test.ticket,
            Report {
                icon: Icon::Paused,
                title: "重连测试已结束",
                body: message.into(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Fake;
    use super::*;
    #[test]
    fn real_trial_never_bypasses_allowed_profiles_or_dry_run() {
        let s = Fake::new();
        let a = Adapter::simulated(State::Up);
        let mut t = Tracker::default();
        let mut opt = Options::default();
        assert_eq!(permitted(&s, &a, &opt, &t).unwrap(), "Home");
        t.rules = Rules {
            mode: Mode::Selected,
            selected: vec!["Office".into()],
        };
        assert!(permitted(&s, &a, &opt, &t).is_err());
        opt.last_only = true;
        assert!(permitted(&s, &a, &opt, &t).is_ok());
        opt.dry_run = true;
        assert!(permitted(&s, &a, &opt, &t).is_err());
        opt.dry_run = false;
        assert!(permitted(&s, &Adapter::simulated(State::Down), &opt, &t).is_err());
    }
}
