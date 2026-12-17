//! 用内存中的网卡和虚拟秒数运行实际守护策略，不打开 WLAN 会话。
use super::{Adapter, Attempt, Health, Icon, Id, Network, Options, Report, State, Tracker};
use std::{cell::Cell, io};

const ORIGINAL: &str = "模拟原网络";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Online,
    Local,
    Disconnected,
    Restored,
}

struct MemoryNetwork(Cell<Phase>);

impl Network for MemoryNetwork {
    fn profiles(&self, _: Id) -> io::Result<Vec<String>> {
        // 让备选网络排在前面，确保策略确实优先恢复原网络。
        Ok(vec!["模拟备选网络".into(), ORIGINAL.into()])
    }

    fn automatic(&self, _: Id, _: &str) -> io::Result<bool> {
        Ok(true)
    }

    fn enabled(&self, _: Id) -> io::Result<bool> {
        Ok(true)
    }

    fn current(&self, _: Id) -> io::Result<String> {
        if self.0.get() == Phase::Disconnected {
            return Err(io::Error::other("模拟网卡尚未连接"));
        }
        Ok(ORIGINAL.into())
    }

    fn sample(&self, adapter: &Adapter, _: Option<&str>) -> (u32, Health) {
        let health = match self.0.get() {
            Phase::Online | Phase::Restored => Health::Internet,
            Phase::Local => Health::Local,
            Phase::Disconnected => Health::Unknown,
        };
        (adapter.index, health)
    }

    fn disconnect_if_lost(
        &self,
        adapter: &Adapter,
        profile: &str,
        _: Option<&str>,
        index: u32,
    ) -> io::Result<bool> {
        if profile != ORIGINAL || index != adapter.index || self.0.get() != Phase::Local {
            return Ok(false);
        }
        self.0.set(Phase::Disconnected);
        Ok(true)
    }

    fn connect(&self, _: Id, profile: &str) -> io::Result<bool> {
        if profile != ORIGINAL || self.0.get() != Phase::Disconnected {
            return Ok(false);
        }
        self.0.set(Phase::Restored);
        Ok(true)
    }
}

fn simulate(opt: &Options) -> io::Result<bool> {
    let net = MemoryNetwork(Cell::new(Phase::Online));
    let mut tracker = Tracker::default();
    let mut adapter = Adapter {
        id: Id::default(),
        name: "模拟无线网卡".into(),
        state: State::Up,
        index: 1,
    };
    tracker.check(&net, &adapter, opt, 0)?;
    if tracker.previous != Some((State::Up, Health::Internet)) {
        return Ok(false);
    }
    net.0.set(Phase::Local);
    // 第 1 秒起失去外网，持续满 60 秒前不应断开。
    for now in [1, 16, 31, 46, 60] {
        tracker.check(&net, &adapter, opt, now)?;
        if tracker.attempt != Attempt::None || net.0.get() != Phase::Local {
            return Ok(false);
        }
    }
    tracker.check(&net, &adapter, opt, 61)?;
    if tracker.attempt != Attempt::Repair || net.0.get() != Phase::Disconnected {
        return Ok(false);
    }
    adapter.state = State::Down;
    for now in [62, 63] {
        tracker.check(&net, &adapter, opt, now)?;
        if tracker.attempt != Attempt::None {
            return Ok(false);
        }
    }
    tracker.check(&net, &adapter, opt, 64)?;
    if tracker.attempt != Attempt::Connect || net.0.get() != Phase::Restored {
        return Ok(false);
    }
    adapter.state = State::Up;
    tracker.check(&net, &adapter, opt, 65)?;
    Ok(tracker.previous == Some((State::Up, Health::Internet))
        && tracker.recent.as_deref() == Some(ORIGINAL))
}

pub fn internet() -> Report {
    let opt = Options {
        quiet: true,
        internet: true,
        ..Options::default()
    };
    if matches!(simulate(&opt), Ok(true)) {
        Report {
            icon: Icon::Online,
            title: "外网中断模拟通过",
            body: "模拟外网中断持续 60 秒后，守护程序触发修复，重新连上原 Wi-Fi 并恢复上网。\r\n\r\n本次使用模拟网卡，未断开真实网络。".into(),
        }
    } else {
        Report {
            icon: Icon::Retry,
            title: "外网中断模拟失败",
            body: "守护程序未按预期完成外网修复和原网络重连。\r\n\r\n本次使用模拟网卡，未断开真实网络。".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulation_reports_confirmed_recovery_without_real_network_access() {
        let report = internet();
        assert_eq!(report.icon, Icon::Online);
        assert_eq!(report.title, "外网中断模拟通过");
        assert!(report.body.contains("未断开真实网络"));
    }

    #[test]
    fn cannot_pass_without_actual_repair_and_reconnect_decisions() {
        for (internet, dry_run) in [(false, false), (true, true)] {
            let opt = Options {
                quiet: true,
                internet,
                dry_run,
                ..Options::default()
            };
            assert!(!simulate(&opt).unwrap());
        }
    }
}
