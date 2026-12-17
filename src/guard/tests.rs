//! 不调用任何系统网络 API，直接驱动生产环境使用的 Tracker。
use super::*;
use std::cell::{Cell, RefCell};

pub(super) struct Fake {
    enabled: Cell<bool>,
    current: Cell<&'static str>,
    sample: Cell<(u32, Health)>,
    attempts: RefCell<Vec<String>>,
    repairs: Cell<usize>,
}

impl Fake {
    pub(super) fn new() -> Self {
        Self {
            enabled: Cell::new(true),
            current: Cell::new("Home"),
            sample: Cell::new((3, Health::Internet)),
            attempts: RefCell::default(),
            repairs: Cell::new(0),
        }
    }
}

impl Network for Fake {
    fn profiles(&self, _: Id) -> io::Result<Vec<String>> {
        Ok(vec!["Office".into(), "Manual".into(), "Home".into()])
    }
    fn automatic(&self, _: Id, name: &str) -> io::Result<bool> {
        Ok(name != "Manual")
    }
    fn enabled(&self, _: Id) -> io::Result<bool> {
        Ok(self.enabled.get())
    }
    fn current(&self, _: Id) -> io::Result<String> {
        if self.current.get().is_empty() {
            Err(io::Error::from_raw_os_error(5))
        } else {
            Ok(self.current.get().into())
        }
    }
    fn sample(&self, _: &Adapter, _: Option<&str>) -> (u32, Health) {
        self.sample.get()
    }
    fn connect(&self, _: Id, name: &str) -> io::Result<bool> {
        self.attempts.borrow_mut().push(name.to_string());
        Ok(true)
    }
    fn disconnect_if_lost(
        &self,
        _: &Adapter,
        name: &str,
        _: Option<&str>,
        index: u32,
    ) -> io::Result<bool> {
        assert_eq!(self.sample.get(), (index, Health::Local));
        assert_eq!(name, self.current.get());
        self.repairs.set(self.repairs.get() + 1);
        Ok(true)
    }
}

#[test]
fn drop_retries_recovery_and_new_outage() {
    let s = Fake::new();
    let opt = Options::default();
    let mut t = Tracker {
        recent: Some("Home".into()),
        ..Tracker::default()
    };
    let mut tick = |n, state| t.check(&s, &Adapter::simulated(state), &opt, n).unwrap();
    assert_eq!(tick(0, State::Up), 120);
    assert_eq!(tick(10, State::Down), 2);
    assert_eq!(tick(11, State::Down), 1);
    assert_eq!(tick(12, State::Down), 4);
    tick(13, State::Busy);
    tick(14, State::Down);
    assert_eq!(*s.attempts.borrow(), ["Home"]);
    tick(16, State::Down);
    tick(17, State::Up);
    tick(60, State::Down);
    tick(62, State::Down);
    assert_eq!(*s.attempts.borrow(), ["Home", "Office", "Home"]);
    assert_eq!(s.repairs.get(), 0);
}

#[test]
fn last_only_stays_with_the_last_connected_network_across_retries() {
    let s = Fake::new();
    let opt = Options {
        last_only: true,
        ..Options::default()
    };
    let mut t = Tracker::default();
    let up = Adapter::simulated(State::Up);
    let down = Adapter::simulated(State::Down);
    t.check(&s, &up, &opt, 0).unwrap();
    for n in [10, 12, 16, 24, 40, 72, 132] {
        t.check(&s, &down, &opt, n).unwrap();
    }
    assert_eq!(*s.attempts.borrow(), ["Home"; 6]);
    s.current.set("Office");
    t.check(&s, &up, &opt, 200).unwrap();
    t.check(&s, &down, &opt, 201).unwrap();
    t.check(&s, &down, &opt, 203).unwrap();
    assert_eq!(s.attempts.borrow().last().unwrap(), "Office");
}

#[test]
fn last_only_never_guesses_if_profile_unknown_or_no_longer_saved() {
    let s = Fake::new();
    let opt = Options {
        last_only: true,
        ..Options::default()
    };
    for current in ["", "Removed"] {
        let mut t = Tracker::default();
        s.current.set(current);
        t.check(&s, &Adapter::simulated(State::Up), &opt, 0)
            .unwrap();
        for n in [1, 3, 7, 15, 31, 63] {
            t.check(&s, &Adapter::simulated(State::Down), &opt, n)
                .unwrap();
        }
    }
    assert!(s.attempts.borrow().is_empty());
}

#[test]
fn no_actions_when_radio_disabled_or_profile_missing() {
    let s = Fake::new();
    let a = Adapter::simulated(State::Down);
    let mut t = Tracker::default();
    s.enabled.set(false);
    for n in [0, 2, 30, 600] {
        assert_eq!(t.check(&s, &a, &Options::default(), n).unwrap(), 30);
    }
    s.enabled.set(true);
    let opt = Options {
        profile: Some("Missing".into()),
        ..Options::default()
    };
    for n in [601, 603, 700] {
        t.check(&s, &a, &opt, n).unwrap();
    }
    assert!(s.attempts.borrow().is_empty());
}

#[test]
fn selected_mode_skips_unchecked_recent_and_accepts_checked_manual_networks() {
    let s = Fake::new();
    for recent in [None, Some("Home".to_string()), Some("Manual".to_string())] {
        let manual_first = recent.as_deref() == Some("Manual");
        let mut t = Tracker {
            recent,
            rules: Rules {
                mode: Mode::Selected,
                selected: vec!["Office".into(), "Manual".into()],
            },
            ..Tracker::default()
        };
        s.attempts.borrow_mut().clear();
        for n in [0, 2, 6, 14, 30] {
            t.check(&s, &Adapter::simulated(State::Down), &Options::default(), n)
                .unwrap();
        }
        let expected = if manual_first {
            ["Manual", "Office", "Manual", "Office"]
        } else {
            ["Office", "Manual", "Office", "Manual"]
        };
        assert_eq!(*s.attempts.borrow(), expected);
    }
}

#[test]
fn selected_mode_does_not_disconnect_unchecked_network_for_internet_repair() {
    let s = Fake::new();
    let opt = Options {
        internet: true,
        ..Options::default()
    };
    let mut t = Tracker {
        rules: Rules {
            mode: Mode::Selected,
            selected: vec!["Office".into()],
        },
        ..Tracker::default()
    };
    let up = Adapter::simulated(State::Up);
    t.check(&s, &up, &opt, 0).unwrap();
    s.sample.set((3, Health::Local));
    for n in [1, 16, 31, 61, 125, 220] {
        t.check(&s, &up, &opt, n).unwrap();
    }
    assert_eq!(s.repairs.get(), 0);
    assert!(s.attempts.borrow().is_empty());
}

#[test]
fn missing_allowed_networks_do_not_fall_back_and_saved_last_mode_survives() {
    let s = Fake::new();
    let opt = Options::default();
    let mut t = Tracker {
        recent: Some("Home".into()),
        rules: Rules {
            mode: Mode::Selected,
            selected: vec!["Gone".into()],
        },
        ..Tracker::default()
    };
    let down = Adapter::simulated(State::Down);
    for n in [0, 2, 6, 14, 30] {
        t.check(&s, &down, &opt, n).unwrap();
    }
    assert!(s.attempts.borrow().is_empty());
    t.rules.mode = Mode::Last;
    for n in [62, 122, 182] {
        t.check(&s, &down, &opt, n).unwrap();
    }
    assert_eq!(*s.attempts.borrow(), ["Home"; 3]);
}

#[test]
fn continuous_loss_repairs_same_saved_network_and_dry_run_never_writes() {
    for dry_run in [false, true] {
        let s = Fake::new();
        let opt = Options {
            internet: true,
            dry_run,
            ..Options::default()
        };
        let mut t = Tracker::default();
        let a = Adapter::simulated(State::Up);
        t.check(&s, &a, &opt, 0).unwrap();
        s.sample.set((3, Health::Local));
        for n in [10, 25, 40, 69] {
            t.check(&s, &a, &opt, n).unwrap();
        }
        assert_eq!(s.repairs.get(), 0);
        t.check(&s, &a, &opt, 70).unwrap();
        let down = Adapter::simulated(State::Down);
        t.check(&s, &down, &opt, 71).unwrap();
        t.check(&s, &down, &opt, 73).unwrap();
        if dry_run {
            assert!(s.attempts.borrow().is_empty());
            assert_eq!(s.repairs.get(), 0);
        } else {
            assert_eq!(*s.attempts.borrow(), ["Home"]);
            assert_eq!(s.repairs.get(), 1);
        }
    }
}

#[test]
fn never_repair_after_profile_change_permission_loss_or_bridge_replacement() {
    for (profile, index) in [("Office", 3), ("", 3), ("Home", 4)] {
        let s = Fake::new();
        let opt = Options {
            internet: true,
            ..Options::default()
        };
        let mut t = Tracker::default();
        let a = Adapter::simulated(State::Up);
        t.check(&s, &a, &opt, 0).unwrap();
        s.sample.set((3, Health::Local));
        t.check(&s, &a, &opt, 1).unwrap();
        t.check(&s, &a, &opt, 16).unwrap();
        s.sample.set((index, Health::Local));
        s.current.set(profile);
        for n in [61, 76, 130, 200, 600] {
            t.check(&s, &a, &opt, n).unwrap();
        }
        assert_eq!(s.repairs.get(), 0);
        assert!(s.attempts.borrow().is_empty());
    }
}

#[test]
fn check_distinguishes_wait_submit_retry_and_recovery() {
    let s = Fake::new();
    let mut t = Tracker::default();
    let down = Adapter::simulated(State::Down);
    let up = Adapter::simulated(State::Up);
    let opt = Options::default();
    for (now, a, expected) in [
        (0, &down, "等待重试"),
        (2, &down, "已提交重连请求"),
        (2, &down, "等待重试"),
        (3, &up, "无需重连"),
        (3, &up, "无需重连"),
    ] {
        let delay = t.check(&s, a, &opt, now).unwrap();
        assert!(t.describe(a, &opt, delay).contains(expected));
    }
    assert_eq!(*s.attempts.borrow(), ["Office"]);
}

#[test]
fn automatic_status_works_without_enabling_disconnection() {
    let s = Fake::new();
    let mut t = Tracker::default();
    let up = Adapter::simulated(State::Up);
    let opt = Options::default();
    assert_eq!(t.check(&s, &up, &opt, 0).unwrap(), 120);
    assert!(t.describe(&up, &opt, 120).contains("可上网"));
    s.sample.set((3, Health::Local));
    for time in [1, 16, 31, 61, 125, 220] {
        assert_eq!(t.check(&s, &up, &opt, time).unwrap(), 120);
        assert!(t.describe(&up, &opt, 120).contains("外网修复已关闭"));
    }
    assert_eq!(s.repairs.get(), 0);
    assert!(s.attempts.borrow().is_empty());
}

#[test]
fn paused_check_reports_all_adapters_and_never_connects() {
    let s = Fake::new();
    let opt = Options {
        internet: true,
        ..Options::default()
    };
    let report = paused_report(
        &s,
        &[
            Adapter::simulated(State::Up),
            Adapter::simulated(State::Down),
        ],
        &opt,
    );
    for text in ["未执行重连", "可上网", "已断开"] {
        assert!(report.body.contains(text));
    }
    assert!(paused_report(&s, &[], &opt).body.contains("未找到"));
    assert_eq!(s.repairs.get(), 0);
    assert!(s.attempts.borrow().is_empty());
}
