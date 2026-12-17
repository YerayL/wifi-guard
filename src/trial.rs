//! 单次重连测试的判定。所有样本和事件必须来自本次测试选中的无线接口。
use crate::policy::{Health, State};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(45);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Waiting,
    /// 已确认重新连上原配置，Windows 同时报告可上网。
    Recovered,
    /// 已确认重新连上原配置，外网未确认。
    LinkOnly,
    WrongNetwork,
    /// 未观察到断开，或无法核实当前配置名。
    NotVerified,
    /// 已观察到断开，截止时未恢复无线连接。
    Timeout,
}

pub struct Trial {
    pub name: String,
    started: Instant,
    had_internet: bool,
    disconnected: bool,
    on_expiry: Outcome,
    result: Outcome,
}

impl Trial {
    pub fn new(name: String, now: Instant, had_internet: bool) -> Self {
        Self {
            name,
            started: now,
            had_internet,
            disconnected: false,
            on_expiry: Outcome::NotVerified,
            result: Outcome::Waiting,
        }
    }

    /// disconnected_event 仅接受本次断开请求之后的断开事件。连接完成事件本身不足为证。
    pub fn observe(
        &mut self,
        state: State,
        current: Option<&str>,
        health: Health,
        disconnected_event: bool,
        now: Instant,
    ) -> Outcome {
        use Outcome::*;
        if self.result != Waiting {
            return self.result;
        }
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed > LIMIT {
            // 休眠或服务阻塞后迟到的样本，不能用来证明在时限内成功。
            self.result = self.on_expiry;
            return self.result;
        }

        // 即便轮询没有捕获到瞬时断线，WLAN 事件也能证明断开确实发生过。
        self.disconnected |= disconnected_event || state == State::Down;
        let evidence = match (state, current.filter(|name| !name.is_empty())) {
            (State::Up, Some(name)) if name != self.name => WrongNetwork,
            _ if !self.disconnected => NotVerified,
            (State::Up, None) => NotVerified,
            (State::Up, Some(_)) if health == Health::Internet => Recovered,
            (State::Up, Some(_)) => LinkOnly,
            _ => Timeout,
        };
        self.on_expiry = evidence;
        // 系统外网提示可能晚于无线关联恢复。测试前可上网时，预留剩余时间等待它恢复。
        if elapsed == LIMIT
            || matches!(evidence, Recovered | WrongNetwork)
            || (evidence == LinkOnly && !self.had_internet)
        {
            self.result = evidence;
        }
        self.result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Health::*;
    use Outcome::*;
    use State::*;

    const HOME: Option<&str> = Some("原网络");

    #[test]
    fn busy_and_unchanged_link_do_not_prove_a_disconnect() {
        let t = Instant::now();
        let mut test = Trial::new("原网络".into(), t, true);
        for state in [Up, Busy, Off, Up] {
            assert_eq!(test.observe(state, HOME, Internet, false, t), Waiting);
        }
        assert_eq!(
            test.observe(Up, HOME, Internet, false, t + LIMIT),
            NotVerified
        );
    }

    #[test]
    fn sampled_drop_and_delayed_internet_recovery() {
        let t = Instant::now();
        let mut test = Trial::new("原网络".into(), t, true);
        assert_eq!(test.observe(Down, HOME, Internet, false, t), Waiting);
        assert_eq!(test.observe(Up, HOME, Local, false, t), Waiting);
        assert_eq!(test.observe(Up, HOME, Unknown, false, t), Waiting);
        assert_eq!(
            test.observe(Up, HOME, Internet, false, t + LIMIT),
            Recovered
        );
    }

    #[test]
    fn fast_recovery_requires_event_and_matching_name() {
        let t = Instant::now();
        let mut test = Trial::new("原网络".into(), t, true);
        assert_eq!(test.observe(Up, HOME, Internet, true, t), Recovered);
        let mut other = Trial::new("Home".into(), t, true);
        assert_eq!(
            other.observe(Up, Some("home"), Internet, true, t),
            WrongNetwork
        );
        assert_eq!(
            other.observe(Up, Some("Home"), Internet, true, t),
            WrongNetwork
        );
    }

    #[test]
    fn missing_profile_never_reports_success() {
        let t = Instant::now();
        let mut test = Trial::new("原网络".into(), t, true);
        assert_eq!(test.observe(Up, None, Internet, true, t), Waiting);
        assert_eq!(
            test.observe(Up, Some(""), Internet, false, t + LIMIT),
            NotVerified
        );
    }

    #[test]
    fn link_only_is_distinct_from_internet_recovery() {
        let t = Instant::now();
        let mut local = Trial::new("原网络".into(), t, false);
        assert_eq!(local.observe(Up, HOME, Unknown, true, t), LinkOnly);
        let mut online = Trial::new("原网络".into(), t, true);
        assert_eq!(online.observe(Up, HOME, Local, true, t), Waiting);
        assert_eq!(
            online.observe(Up, HOME, Unknown, false, t + LIMIT),
            LinkOnly
        );
    }

    #[test]
    fn a_second_drop_and_late_recovery_cannot_pass() {
        let t = Instant::now();
        let mut test = Trial::new("原网络".into(), t, true);
        assert_eq!(test.observe(Up, HOME, Local, true, t), Waiting);
        assert_eq!(test.observe(Down, None, Unknown, false, t), Waiting);
        let late = t + LIMIT + Duration::from_secs(1);
        assert_eq!(test.observe(Up, HOME, Internet, false, late), Timeout);
    }
}
