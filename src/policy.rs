//! 单张网卡的决策逻辑。调用者提供单调时钟（秒），事件仅触发复查，不推进计时。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Up,
    Down,
    Busy,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Internet,
    Local,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Connect,
    Repair,
    Wait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plan {
    pub action: Action,
    /// 距下次检查的秒数，始终为正数。
    pub after: u64,
}

impl Plan {
    fn wait(after: u64) -> Self {
        Self {
            action: Action::Wait,
            after,
        }
    }
}

const GRACE: u64 = 2;
const MAX_RETRY: u64 = 60;
const SAMPLE_GAP: u64 = 15;
const CONFIRM_LOSS: u64 = 60;
const REPAIR_COOLDOWN: u64 = 600;

#[derive(Debug)]
struct Retry {
    since: u64,
    delay: u64,
}

#[derive(Debug)]
struct Loss {
    since: u64,
    second: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Policy {
    retry: Option<Retry>,
    seen_internet: bool,
    loss: Option<Loss>,
    last_repair: Option<u64>,
}

impl Policy {
    pub fn networks_changed(&mut self) {
        // 改选后重新确认状态和计时，仍然保留外网修复的冷却时间。
        self.retry = None;
        self.loss = None;
        self.seen_internet = false;
    }

    pub fn observe(&mut self, now: u64, state: State, health: Health) -> Plan {
        if state != State::Up {
            self.seen_internet = false;
        }
        if state != State::Up || health != Health::Local {
            self.loss = None;
        }
        match state {
            State::Down => self.disconnected(now),
            // 连接请求是异步的。仅凭正在连接或无线关闭不能清除重试限制。
            State::Busy => Plan::wait(5),
            State::Off => Plan::wait(30),
            State::Up => {
                self.retry = None;
                match health {
                    Health::Unknown => Plan::wait(120),
                    Health::Internet => {
                        self.seen_internet = true;
                        Plan::wait(30)
                    }
                    Health::Local if self.seen_internet => self.check_loss(now),
                    Health::Local => Plan::wait(30),
                }
            }
        }
    }

    fn disconnected(&mut self, now: u64) -> Plan {
        let retry = self.retry.get_or_insert(Retry {
            since: now,
            delay: GRACE,
        });
        let elapsed = now.saturating_sub(retry.since);
        if elapsed < retry.delay {
            return Plan::wait(retry.delay - elapsed);
        }
        // 以实际提交时刻重新计时。休眠恢复时不补发错过的请求。
        retry.since = now;
        retry.delay = (retry.delay * 2).min(MAX_RETRY);
        Plan {
            action: Action::Connect,
            after: retry.delay,
        }
    }

    fn check_loss(&mut self, now: u64) -> Plan {
        let loss = self.loss.get_or_insert(Loss {
            since: now,
            second: None,
        });
        let elapsed = now.saturating_sub(loss.since);
        if elapsed < SAMPLE_GAP {
            return Plan::wait(SAMPLE_GAP - elapsed);
        }
        // 记录最早有效的第二次采样。当前观察须能独立作为第三次采样。
        let second = *loss.second.get_or_insert(now);
        let remaining = CONFIRM_LOSS
            .saturating_sub(elapsed)
            .max(SAMPLE_GAP.saturating_sub(now.saturating_sub(second)));
        if remaining > 0 {
            return Plan::wait(remaining.min(SAMPLE_GAP));
        }
        if let Some(last) = self.last_repair {
            let since = now.saturating_sub(last);
            if since < REPAIR_COOLDOWN {
                return Plan::wait((REPAIR_COOLDOWN - since).min(30));
            }
        }
        // 如果实际操作报错，重新采样整段时间，不立即重试。
        self.loss = None;
        Plan {
            action: Action::Repair,
            after: 5,
        }
    }

    pub fn repaired(&mut self, now: u64) {
        self.seen_internet = false;
        self.last_repair = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, Health::*, Plan, Policy, State::*};

    #[test]
    fn reconnect_grace_backoff_cap_and_reset() {
        let mut p = Policy::default();
        let mut now = 42;
        assert_eq!(p.observe(now, Down, Unknown), Plan::wait(2));
        now += 2;
        for after in [4, 8, 16, 32, 60, 60, 60] {
            assert_eq!(p.observe(now - 1, Down, Unknown), Plan::wait(1));
            assert_eq!(
                p.observe(now, Down, Unknown),
                Plan {
                    action: Connect,
                    after
                }
            );
            for _ in 0..100 {
                assert_eq!(p.observe(now, Down, Unknown), Plan::wait(after));
            }
            now += after;
        }
        assert_eq!(p.observe(now, Up, Unknown), Plan::wait(120));
        assert_eq!(p.observe(now, Down, Unknown), Plan::wait(2));
        assert_eq!(p.observe(now + 2, Down, Unknown).after, 4);
    }

    #[test]
    fn switching_or_disabled_never_attempts_or_resets_backoff() {
        let mut p = Policy::default();
        assert_eq!(p.observe(0, Busy, Local), Plan::wait(5));
        assert_eq!(p.observe(1, Off, Local), Plan::wait(30));
        assert_eq!(p.observe(2, Down, Unknown), Plan::wait(2));
        assert_eq!(p.observe(4, Down, Unknown).action, Connect);
        assert_eq!(p.observe(5, Busy, Unknown), Plan::wait(5));
        assert_eq!(p.observe(6, Off, Unknown), Plan::wait(30));
        assert_eq!(p.observe(7, Down, Unknown), Plan::wait(1));
        assert_eq!(p.observe(8, Down, Unknown).after, 8);
        assert_eq!(p.observe(1000, Busy, Local), Plan::wait(5));
        assert_eq!(p.observe(1001, Down, Unknown).after, 16);
        assert_eq!(p.observe(1001, Down, Unknown), Plan::wait(16));
    }

    #[test]
    fn local_only_network_and_new_connection_have_no_baseline() {
        for state in [Down, Busy, Off] {
            let mut p = Policy::default();
            for now in [0, 15, 60, 120, 600] {
                assert_eq!(p.observe(now, Up, Local), Plan::wait(30));
            }
            assert_eq!(p.observe(601, Up, Internet), Plan::wait(30));
            p.observe(602, Up, Local);
            p.observe(617, Up, Local);
            p.observe(618, state, Internet);
            for now in [662, 677, 722, 1400] {
                assert_eq!(p.observe(now, Up, Local), Plan::wait(30));
            }
        }
    }

    #[test]
    fn elapsed_time_and_three_separated_samples_are_both_required() {
        let mut p = Policy::default();
        p.observe(0, Up, Internet);
        assert_eq!(p.observe(1, Up, Local), Plan::wait(15));
        for _ in 0..100 {
            assert_eq!(p.observe(15, Up, Local), Plan::wait(1));
        }
        assert_eq!(p.observe(61, Up, Local), Plan::wait(15));
        assert_eq!(p.observe(75, Up, Local), Plan::wait(1));
        assert_eq!(p.observe(76, Up, Local).action, Repair);
    }

    #[test]
    fn recovered_or_unknown_interrupts_consecutive_local_samples() {
        for health in [Internet, Unknown] {
            let mut p = Policy::default();
            p.observe(0, Up, Internet);
            p.observe(1, Up, Local);
            p.observe(16, Up, Local);
            assert_eq!(p.observe(60, Up, health).action, Wait);
            for now in 61..121 {
                assert_eq!(p.observe(now, Up, Local).action, Wait);
            }
            assert_eq!(p.observe(121, Up, Local).action, Repair);
        }
    }

    #[test]
    fn continuous_failure_never_repeats_and_cooldown_survives_reconnect() {
        let mut p = Policy::default();
        p.observe(0, Up, Internet);
        p.observe(1, Up, Local);
        p.observe(16, Up, Local);
        assert_eq!(p.observe(61, Up, Local).action, Repair);
        p.repaired(61);
        p.observe(62, Down, Unknown);
        p.observe(63, Up, Internet);
        p.observe(64, Up, Local);
        p.observe(79, Up, Local);
        assert_eq!(p.observe(124, Up, Local), Plan::wait(30));
        assert_eq!(p.observe(660, Up, Local), Plan::wait(1));
        assert_eq!(p.observe(661, Up, Local).action, Repair);
        p.repaired(661);
        for now in [661, 676, 721, 1261, 1861, 3600] {
            assert_eq!(p.observe(now, Up, Local), Plan::wait(30));
        }
    }

    #[test]
    fn rejected_repair_requires_new_samples_but_does_not_consume_cooldown() {
        let mut p = Policy::default();
        p.observe(0, Up, Internet);
        for t in [1, 16, 60] {
            assert_eq!(p.observe(t, Up, Local).action, Wait);
        }
        assert_eq!(p.observe(61, Up, Local).action, Repair);
        for t in [62, 77, 121] {
            assert_eq!(p.observe(t, Up, Local).action, Wait);
        }
        assert_eq!(p.observe(122, Up, Local).action, Repair);
    }
}
