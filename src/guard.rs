use crate::{
    Options,
    check_ui::{self, Report},
    control,
    policy::{Action, Health, Policy, State},
    preferences::{self, Mode, Rules},
    profiles,
    tray::{self, Icon},
    wlan::{self, Adapter, Id, Network, Session},
};
use std::{io, time::Instant};
mod journal;
mod live;
pub(crate) mod simulation;

macro_rules! log {
    ($opt:expr, $($arg:tt)*) => {
        if !$opt.quiet { println!($($arg)*); }
    }
}

fn label(state: State) -> &'static str {
    match state {
        State::Up => "已连接",
        State::Down => "已断开",
        State::Busy => "正在切换或连接",
        State::Off => "无线或自动配置已关闭，或接口不可用",
    }
}

fn internet(health: Health) -> &'static str {
    match health {
        Health::Internet => "可上网",
        Health::Local => "仅本地或无网络",
        Health::Unknown => "未确认（接口无联网提示或需要网页登录）",
    }
}

pub fn status(list: bool, opt: &Options) -> io::Result<()> {
    if !list {
        let mode = if !control::running()? {
            "未运行"
        } else if control::observing()? {
            "运行中（只观察）"
        } else {
            "运行中"
        };
        println!("WiFi Guard  ·  {mode}");
    }
    let session = Session::open()?;
    let mut adapters = session.adapters()?;
    adapters.retain(|a| {
        opt.adapter
            .as_ref()
            .is_none_or(|name| name.eq_ignore_ascii_case(&a.name))
    });
    if adapters.is_empty() {
        println!("没有发现无线网卡。");
    }
    for a in adapters {
        if list {
            println!("[{}]  已保存的配置", a.name);
            for name in session.profiles(a.id)? {
                let mode = match session.automatic(a.id, &name) {
                    Ok(true) => "自动",
                    Ok(false) => "手动或不适用",
                    Err(_) => "无法读取",
                };
                println!("  {name}  [{mode}]");
            }
        } else {
            let enabled = session.enabled(a.id)?;
            let state = if a.state == State::Down && !enabled {
                State::Off
            } else {
                a.state
            };
            print!("[{}]  {}", a.name, label(state));
            if !enabled && state == State::Up {
                print!("  ·  自动配置或无线已关闭");
            }
            if state == State::Up {
                let (index, hint) = a.sample(opt.via.as_deref());
                let via = opt.via.as_deref().unwrap_or("自动识别");
                print!("  ·  {via}（接口 {index}）{}", internet(hint));
            }
            println!();
        }
    }
    Ok(())
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    #[default]
    None,
    NoRecent,
    NoMatch,
    Connect,
    Repair,
    Skipped,
    DryRun,
}

#[derive(Default)]
struct Tracker {
    policy: Policy,
    recent: Option<String>,
    cursor: usize,
    baseline: Option<(String, u32)>,
    previous: Option<(State, Health)>,
    observed: Option<Health>,
    warned: bool,
    last_checked: bool,
    rules: Rules,
    revision: Option<u64>,
    attempt: Attempt,
    target: Option<String>,
    repair_error: bool,
}

impl Tracker {
    fn sync_rules(&mut self, id: Id, opt: &Options) -> io::Result<()> {
        if opt.last_only || opt.profile.is_some() {
            return Ok(());
        }
        let revision = preferences::revision();
        if self.revision != Some(revision) {
            let new = preferences::load(id)?;
            if self.rules != new {
                self.rules = new;
                self.cursor = 0;
                self.baseline = None;
                self.last_checked = false;
                self.policy.networks_changed();
            }
            self.revision = Some(revision);
        }
        Ok(())
    }

    fn last_only(&self, opt: &Options) -> bool {
        opt.last_only || (opt.profile.is_none() && self.rules.mode == Mode::Last)
    }

    fn check(&mut self, s: &impl Network, a: &Adapter, opt: &Options, now: u64) -> io::Result<u64> {
        self.attempt = Attempt::None;
        self.target = None;
        self.repair_error = false;
        self.observed = None;
        let state = if a.state == State::Down && !s.enabled(a.id)? {
            State::Off
        } else {
            a.state
        };
        let mut health = Health::Unknown;
        let last_only = self.last_only(opt);
        let selected_only =
            !last_only && opt.profile.is_none() && self.rules.mode == Mode::Selected;
        if state != State::Up || !last_only {
            self.last_checked = false;
        }
        if state == State::Up {
            self.cursor = 0;
            // 显示用的联网提示和可以触发修复的状态分开，未授权时不向策略报告外网故障。
            let (index, hint) = s.sample(a, opt.via.as_deref());
            self.observed = Some(hint);
            // 严格模式在启动或首次连上时记住配置。无位置权限时仍可接收断开通知。
            if last_only && !self.last_checked && !opt.internet {
                self.last_checked = true;
                if let Ok(name) = s.current(a.id) {
                    self.recent = Some(name);
                }
            }
            if opt.internet {
                // 把外网基线绑定到配置名，避免切换到另一张只提供局域网的网络后误断。
                match s.current(a.id) {
                    Ok(name)
                        if opt.profile.as_ref().is_none_or(|p| p == &name)
                            && (!selected_only || self.rules.selected.contains(&name)) =>
                    {
                        self.warned = false;
                        self.recent = Some(name.clone());
                        if hint == Health::Internet {
                            self.baseline = Some((name, index));
                            health = hint;
                        } else if self
                            .baseline
                            .as_ref()
                            .is_some_and(|(p, i)| *p == name && *i == index)
                        {
                            health = hint;
                        } else {
                            self.baseline = None;
                        }
                    }
                    Ok(_) => {
                        self.warned = false;
                        self.baseline = None;
                    }
                    Err(err) => {
                        self.baseline = None;
                        if !self.warned {
                            log!(
                                opt,
                                "[{}] 无法核实配置，暂停外网修复。请检查位置权限。{err}",
                                a.name
                            );
                            self.warned = true;
                        }
                    }
                }
            }
        } else {
            self.baseline = None;
        }
        if self.previous != Some((state, health)) {
            log!(opt, "[{}] {}", a.name, label(state));
            if opt.internet && state == State::Up {
                log!(opt, "[{}] 外网检测结果为{}", a.name, internet(health));
            }
            self.previous = Some((state, health));
        }
        let plan = self.policy.observe(now, state, health);
        let mut delay = plan.after;
        if opt.internet && state == State::Up {
            delay = delay.min(30);
        }
        match plan.action {
            Action::Connect => {
                let pinned = if last_only {
                    let Some(name) = self.recent.as_deref() else {
                        self.attempt = Attempt::NoRecent;
                        log!(opt, "[{}] 未能识别上次的网络，跳过其他配置。", a.name);
                        return Ok(delay);
                    };
                    Some(name)
                } else {
                    opt.profile.as_deref()
                };
                let saved = s.profiles(a.id)?;
                let mut failure = None;
                let name = if selected_only {
                    profiles::choose_selected(
                        &saved,
                        &self.rules.selected,
                        self.recent.as_deref(),
                        &mut self.cursor,
                    )
                } else {
                    profiles::choose(
                        &saved,
                        pinned,
                        self.recent.as_deref(),
                        &mut self.cursor,
                        |name| match s.automatic(a.id, name) {
                            Ok(automatic) => automatic,
                            Err(e) => {
                                failure = Some(e);
                                false
                            }
                        },
                    )
                };
                let Some(name) = name else {
                    if let Some(err) = failure {
                        return Err(err);
                    }
                    self.attempt = Attempt::NoMatch;
                    log!(
                        opt,
                        "[{}] 没有符合条件的已保存配置，{delay} 秒后再查。",
                        a.name
                    );
                    return Ok(delay);
                };
                self.target = Some(name.to_owned());
                if opt.dry_run {
                    self.attempt = Attempt::DryRun;
                    log!(opt, "[{}] 只观察，跳过重连。", a.name);
                } else if preferences::if_current(self.revision, || s.connect(a.id, name))? {
                    self.attempt = Attempt::Connect;
                    log!(opt, "[{}] 已提交重连请求，等待系统确认。", a.name);
                } else {
                    self.attempt = Attempt::Skipped;
                }
            }
            Action::Repair => {
                self.attempt = Attempt::Skipped;
                if let Some((name, index)) = self.baseline.as_ref() {
                    // 外网修复必须能用同一配置恢复连接。明确指定时才允许手动配置。
                    let acceptable = if selected_only {
                        self.rules.selected.contains(name)
                    } else {
                        last_only
                            || opt.profile.as_ref() == Some(name)
                            || s.automatic(a.id, name)?
                    };
                    if acceptable && s.profiles(a.id)?.contains(name) {
                        if opt.dry_run {
                            self.attempt = Attempt::DryRun;
                            log!(opt, "[{}] 只观察，跳过外网修复。", a.name);
                            self.policy.repaired(now);
                        } else if preferences::if_current(self.revision, || {
                            s.disconnect_if_lost(a, name, opt.via.as_deref(), *index)
                        })
                        .inspect_err(|_| self.repair_error = true)?
                        {
                            self.attempt = Attempt::Repair;
                            self.policy.repaired(now);
                            self.recent = Some(name.clone());
                            self.baseline = None;
                            log!(opt, "[{}] 持续失去外网，准备重新关联同一配置。", a.name);
                            delay = 1;
                        }
                    }
                }
            }
            Action::Wait => {}
        }
        Ok(delay)
    }
}

fn connection_info(hint: Health) -> &'static str {
    match hint {
        Health::Internet => "Windows 显示可上网",
        Health::Local => "Windows 显示仅本地连接或无网络",
        Health::Unknown => "暂时无法确认外网状态",
    }
}

impl Tracker {
    fn describe(&self, a: &Adapter, opt: &Options, next: u64) -> String {
        let state = self.previous.map_or(a.state, |p| p.0);
        let mut result = format!("{}  ·  {}", a.name, label(state));
        if let Some(hint) = self.observed {
            result.push_str("  ·  ");
            result.push_str(connection_info(hint));
        }
        let message = match self.attempt {
            Attempt::Connect => "已提交重连请求，正在等待 Windows 确认。",
            Attempt::Repair => "已请求断开，准备重新连接原网络。",
            Attempt::NoRecent => "未识别上次的网络，已跳过其他网络。",
            Attempt::NoMatch => "没有符合重连设置的已保存网络。",
            Attempt::Skipped => "当前条件不满足，本次未执行重连。",
            Attempt::DryRun => "正在模拟检查，本次未执行重连。",
            Attempt::None if opt.dry_run => "只观察，不操作连接。",
            Attempt::None if state == State::Up && self.warned => {
                "无法核实当前网络，已暂停外网修复。请检查位置权限。"
            }
            Attempt::None if self.previous == Some((State::Up, Health::Local)) => {
                "正在复查外网状态，本次未断开 Wi-Fi。"
            }
            Attempt::None if self.observed == Some(Health::Local) && !opt.internet => {
                "外网修复已关闭，本次未断开 Wi-Fi。"
            }
            Attempt::None if self.observed == Some(Health::Local) => {
                "未确认持续外网故障，本次未断开 Wi-Fi。"
            }
            Attempt::None if state == State::Up => "Wi-Fi 保持连接，无需重连。",
            Attempt::None if state == State::Busy => "正在等待系统完成连接。",
            Attempt::None if state == State::Off => "请检查无线开关和网卡状态。",
            Attempt::None if self.last_only(opt) && self.recent.is_none() => {
                "未识别上次的网络，等待可用连接。"
            }
            Attempt::None => "正在等待重试，本次未发起重连。",
        };
        result.push_str("\r\n\r\n");
        result.push_str(message);
        if state != State::Up {
            result.push_str(&format!("约 {next} 秒后复查。"));
        }
        let scope = if opt.profile.is_some() {
            "只连接指定网络".into()
        } else if self.last_only(opt) {
            "只连接上次的 Wi-Fi".into()
        } else if self.rules.mode == Mode::Selected {
            format!("仅允许已勾选的 {} 个网络", self.rules.selected.len())
        } else {
            "优先上次的 Wi-Fi，再尝试其他自动连接的网络".into()
        };
        result.push_str(&format!("\r\n\r\n重连范围  ·  {scope}"));
        result
    }
}

fn paused_report(s: &impl Network, adapters: &[Adapter], opt: &Options) -> Report {
    let mut body = "本次只检查状态，未执行重连。".to_owned();
    for a in adapters {
        body.push_str(&format!("\r\n{}  ·  {}", a.name, label(a.state)));
        if a.state == State::Up {
            body.push_str("  ·  ");
            body.push_str(connection_info(s.sample(a, opt.via.as_deref()).1));
        }
    }
    if adapters.is_empty() {
        body.push_str("\r\n未找到可用的无线网卡。");
    }
    Report {
        icon: Icon::Paused,
        title: "守护已暂停",
        body,
    }
}

fn monitor(s: &Session, initial: &Options) -> io::Result<()> {
    let mut config = initial.clone();
    let opt = &config;
    let subscribed = match s.subscribe() {
        Ok(()) => {
            log!(opt, "已订阅 WLAN 事件。");
            true
        }
        Err(e) => {
            log!(opt, "暂时无法订阅事件，改为每 10 秒复查。{e}");
            false
        }
    };
    let epoch = Instant::now();
    let mut trackers: Vec<(Id, Tracker, journal::Journal)> = vec![];
    let mut trial: Option<live::Live> = None;
    let mut absent = false;
    loop {
        if control::stopping() {
            return Ok(());
        }
        let mut request = check_ui::take();
        let paused = tray::paused();
        if paused {
            live::stop(&mut trial, "守护已暂停，重连测试已停止。");
            let notices = wlan::take_notices();
            for (id, tracker, record) in &mut trackers {
                record.interrupt("守护已暂停，本次记录不再跟踪。");
                if let Some(name) = notices
                    .iter()
                    .find(|n| n.id == *id)
                    .and_then(wlan::Notice::recent)
                {
                    tracker.recent = Some(name.clone());
                }
                tracker.baseline = None;
                tracker.last_checked = false;
            }
            if request.is_none() {
                if !control::wait(u64::MAX)? {
                    return Ok(());
                }
                continue;
            }
        }
        if let Some(current) = tray::options() {
            if current != config {
                config = current;
                for (_, t, _) in &mut trackers {
                    t.baseline = None;
                    t.last_checked = false;
                    t.warned = false;
                    t.cursor = 0;
                }
            }
        }
        let opt = &config;
        // 先取得这一轮的通知，再读实时接口状态，避免把断开之前的状态误报为重连成功。
        let notices = wlan::take_notices();
        let mut adapters = s.adapters().inspect_err(|err| {
            live::stop(&mut trial, "无线服务暂不可用。服务恢复后程序将继续守护。");
            if let Some(ticket) = request {
                check_ui::finish(
                    ticket,
                    Report::failure(format!("暂时无法读取无线网卡。{err}\r\n程序将自动重试。")),
                );
            }
        })?;
        if let Some(name) = &opt.adapter {
            adapters.retain(|a| name.eq_ignore_ascii_case(&a.name));
        }
        if trial.as_ref().is_some_and(|t| !t.valid(&adapters)) {
            live::stop(&mut trial, "网卡或重连设置已改变，已恢复正常守护。");
        }
        if let Some(ticket) = request {
            if let Some(id) = check_ui::target(ticket) {
                request = None;
                match live::Live::start(ticket, id, s, &adapters, opt) {
                    Ok(test) => {
                        trial = Some(test);
                        // 后续须重新枚举，不能用断开前的缓存状态判定恢复。
                        continue;
                    }
                    Err(e) => check_ui::finish(
                        ticket,
                        Report {
                            icon: Icon::Paused,
                            title: "未开始重连测试",
                            body: format!("{e}\r\n\r\n本次未主动断开 Wi-Fi。"),
                        },
                    ),
                }
            } else {
                check_ui::set_targets(
                    ticket,
                    adapters
                        .iter()
                        .filter(|a| a.state == State::Up)
                        .map(|a| (a.id, a.name.clone()))
                        .collect(),
                );
            }
        }
        if paused {
            if let Some(ticket) = request {
                check_ui::finish(ticket, paused_report(s, &adapters, opt));
            }
            continue;
        }
        if adapters.is_empty() && !absent {
            log!(opt, "等待指定的无线网卡出现。");
        }
        absent = adapters.is_empty();
        let mut delay = if absent {
            30
        } else if subscribed {
            120
        } else {
            10
        };
        trackers.retain(|(id, _, _)| adapters.iter().any(|a| a.id == *id));
        let mut status = (Icon::Paused, "等待无线网卡".to_string());
        let mut priority = 0;
        let mut details = Vec::new();
        for a in &adapters {
            let (_, tracker, record) = match trackers.iter().position(|t| t.0 == a.id) {
                Some(i) => &mut trackers[i],
                None => {
                    trackers.push((a.id, Tracker::default(), journal::Journal::default()));
                    trackers.last_mut().unwrap()
                }
            };
            let event = notices.iter().find(|notice| notice.id == a.id);
            if let Some(name) = event.and_then(wlan::Notice::recent) {
                tracker.recent = Some(name.clone());
                tracker.baseline = None;
                tracker.last_checked = false;
            }
            if let Err(err) = tracker.sync_rules(a.id, opt) {
                record.interrupt("无法读取重连设置，本次记录不再跟踪。");
                if trial.as_ref().is_some_and(|t| t.id == a.id) {
                    live::stop(&mut trial, "无法读取重连设置，请检查允许重连的网络。");
                }
                if request.is_some() {
                    details.push(format!("{}  ·  请重新保存重连网络设置。{err}", a.name));
                }
                log!(opt, "[{}] 无法读取网络选择，暂停该网卡重连。{err}", a.name);
                delay = delay.min(30);
                status = (
                    Icon::Paused,
                    format!("{}  ·  请重新保存重连网络设置", a.name),
                );
                priority = 7;
                continue;
            }
            let options = trial
                .as_ref()
                .filter(|t| t.id == a.id)
                .map_or(opt, |t| &t.options);
            let previous = tracker.previous.map(|p| p.0);
            let checked = tracker.check(s, a, options, epoch.elapsed().as_secs());
            let test_done = trial
                .as_mut()
                .filter(|t| t.id == a.id)
                .map(|t| t.update(s, a, tracker, event, checked.as_ref().err()));
            if !opt.dry_run && trial.as_ref().is_none_or(|t| t.id != a.id) {
                record.observe(a, tracker, previous, event, checked.as_ref().err());
            }
            let (rank, icon, title) = match checked {
                Ok(next) => {
                    delay = delay.min(next);
                    if request.is_some() {
                        details.push(tracker.describe(
                            a,
                            opt,
                            next.min(if subscribed { 120 } else { 10 }),
                        ));
                    }
                    match tracker.previous {
                        Some((State::Up, Health::Local)) => (4, Icon::Retry, "正在确认外网状态"),
                        Some((State::Up, _)) if tracker.warned => {
                            (3, Icon::Online, "已连接，外网修复不可用")
                        }
                        Some((State::Up, _)) if tracker.observed == Some(Health::Internet) => {
                            (2, Icon::Online, "已连接，可上网")
                        }
                        Some((State::Up, _)) if tracker.observed == Some(Health::Local) => {
                            (3, Icon::Online, "已连接，仅本地或无网络")
                        }
                        Some((State::Up, _)) => (2, Icon::Online, "已连接"),
                        Some((State::Down, _))
                            if tracker.last_only(opt) && tracker.recent.is_none() =>
                        {
                            (5, Icon::Retry, "未识别上次的网络，等待连接")
                        }
                        Some((State::Down, _)) => (5, Icon::Retry, "已断开，等待重连"),
                        Some((State::Busy, _)) => (4, Icon::Retry, "正在连接"),
                        _ => (1, Icon::Paused, "无线不可用"),
                    }
                }
                Err(err) => {
                    if request.is_some() {
                        details.push(format!(
                            "{}  ·  本次操作失败。{err}\r\n程序将自动重试。",
                            a.name
                        ));
                    }
                    log!(opt, "[{}] 本轮操作失败，将自动重试。{err}", a.name);
                    delay = delay.min(5);
                    (6, Icon::Retry, "操作失败，稍后重试")
                }
            };
            if let Some(done) = test_done {
                if done {
                    trial = None;
                    control::wake();
                } else {
                    delay = delay.min(1);
                }
            }
            if rank > priority {
                status = (icon, format!("{}  ·  {title}", a.name));
                priority = rank;
            }
        }
        if let Some(ticket) = request {
            let title = match priority {
                0 => "未找到无线网卡",
                1 => "无线暂不可用",
                2 | 3 if adapters.len() == 1 => "Wi-Fi 已连接",
                6 => "本次操作失败",
                7 => "请检查重连设置",
                _ => "检查完成",
            };
            if absent {
                details.push("请确认无线网卡已启用。程序将继续等待网卡恢复。".to_string());
            }
            check_ui::finish(
                ticket,
                Report {
                    icon: status.0,
                    title,
                    body: details.join("\r\n\r\n"),
                },
            );
        }
        if opt.quiet {
            tray::publish(status.0, status.1);
        }
        if !control::wait(delay)? {
            return Ok(());
        }
    }
}

pub fn run(opt: &Options) -> io::Result<()> {
    control::initialize(opt.dry_run)?;
    let _tray = if opt.quiet {
        Some(tray::Tray::start(opt.clone())?)
    } else {
        None
    };
    log!(
        opt,
        "WiFi Guard 已启动{}，按 Ctrl+C 停止。",
        if opt.dry_run { "（只观察）" } else { "" }
    );
    // WlanSvc 重启会使原句柄失效。打开失败时仍然响应停止事件。
    let mut delay = 2;
    loop {
        let started = Instant::now();
        match Session::open().and_then(|s| monitor(&s, opt)) {
            Ok(()) => return Ok(()),
            Err(err) => {
                tray::publish(Icon::Retry, "等待 WLAN 服务恢复".into());
                if started.elapsed().as_secs() >= 60 {
                    delay = 2;
                }
                log!(opt, "WLAN 会话不可用，{delay} 秒后重试。{err}");
                if let Some(ticket) = check_ui::take() {
                    check_ui::finish(
                        ticket,
                        Report::failure(format!(
                            "Windows 无线服务不可用。{err}\r\n约 {delay} 秒后重试。"
                        )),
                    );
                }
                if !control::wait(delay)? {
                    return Ok(());
                }
                delay = (delay * 2).min(60);
            }
        }
    }
}

#[cfg(test)]
mod tests;
