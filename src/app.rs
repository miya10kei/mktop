use std::{
    cmp::Ordering,
    collections::{HashMap, VecDeque},
    ops::Deref,
    time::{Duration, Instant},
};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};

use crate::{
    docker::{ContainerAction, ContainerKey, ContainerStats, ContainerSummary, LogLine},
    event::{Event, TopTable},
    system::{KillRequest, KillSignal, ProcessInfo, SystemSnapshot},
    table::Selection,
    tree,
};

pub const MAX_WINDOW: u64 = 600;
const MIN_WINDOW: u64 = 15;
const MAX_LOG_LINES: usize = 5_000;
const PAGE: isize = 10;
const NOTICE_TTL: Duration = Duration::from_secs(5);
const AUTO_LINK_INTERVAL: Duration = Duration::from_secs(5);
const AUTO_LINK_MARGIN: f64 = 5.0;
const TOP_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Panel {
    Cpu,
    Memory,
    Network,
    Disk,
    Usage,
    Temperature,
    Containers,
    Processes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    Cpu,
    Memory,
    Name,
    Pid,
    Uptime,
}

#[derive(Clone, Copy, Debug)]
pub struct Sort {
    pub by: SortBy,
    pub descending: bool,
}

impl Sort {
    fn new(by: SortBy) -> Self {
        Self {
            by,
            descending: matches!(by, SortBy::Cpu | SortBy::Memory | SortBy::Uptime),
        }
    }

    fn choose(&mut self, by: SortBy) {
        if self.by == by {
            self.descending = !self.descending;
        } else {
            *self = Self::new(by);
        }
    }

    fn apply(&self, ordering: Ordering) -> Ordering {
        if self.descending {
            ordering.reverse()
        } else {
            ordering
        }
    }
}

#[derive(Debug)]
pub struct ListState<K> {
    pub selection: Selection<K>,
    pub sort: Sort,
    pub filter: String,
}

impl<K> ListState<K> {
    fn new() -> Self {
        Self {
            selection: Selection::default(),
            sort: Sort::new(SortBy::Cpu),
            filter: String::new(),
        }
    }
}

/// プロセス一覧の1行。`prefix`はツリー表示の罫線。
pub struct ProcessRow<'a> {
    pub prefix: String,
    pub process: &'a ProcessInfo,
}

impl Deref for ProcessRow<'_> {
    type Target = ProcessInfo;

    fn deref(&self) -> &ProcessInfo {
        self.process
    }
}

#[derive(Clone, Debug)]
pub struct Container {
    pub key: ContainerKey,
    pub summary: ContainerSummary,
    pub stats: Option<ContainerStats>,
    pub history: VecDeque<(Instant, ContainerStats)>,
}

impl Container {
    /// 注意が必要な状態の説明。`docker stop`による終了（137・143）は異常とみなさない。
    pub fn alert(&self) -> Option<String> {
        let status = self.summary.status.as_str();
        match self.summary.state.as_str() {
            "running" if status.contains("(unhealthy)") => Some("unhealthy".into()),
            "restarting" => Some("restarting".into()),
            "dead" => Some("dead".into()),
            "exited" => {
                let is_recent = ["second", "minute", "hour"]
                    .iter()
                    .any(|unit| status.contains(unit));
                let is_expected = ["(0)", "(137)", "(143)"]
                    .iter()
                    .any(|code| status.contains(code));
                (is_recent && !is_expected).then(|| shorten_age(status))
            }
            _ => None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.summary.state == "running"
    }

    fn cpu(&self) -> f64 {
        self.stats.as_ref().map_or(-1.0, |s| s.cpu)
    }

    fn mem(&self) -> u64 {
        self.stats.as_ref().map_or(0, |s| s.mem)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostStatus {
    Connecting,
    Up,
    Down(String),
}

#[derive(Debug)]
pub struct Host {
    pub name: String,
    pub status: HostStatus,
}

#[derive(Clone, Debug)]
pub struct Sample {
    pub at: Instant,
    pub cpu: f64,
    pub cores: Vec<f64>,
    pub mem: f64,
    pub swap: f64,
    pub net_rx: f64,
    pub net_tx: f64,
    pub disk_read: f64,
    pub disk_write: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Quit,
    Kill(KillRequest),
    Container {
        key: ContainerKey,
        name: String,
        action: ContainerAction,
    },
    FetchTop(ContainerKey),
    OpenLogs {
        key: ContainerKey,
        session: u64,
    },
    CloseLogs,
}

#[derive(Debug)]
pub struct LogView {
    pub session: u64,
    pub name: String,
    pub lines: VecDeque<LogLine>,
    pub filter: String,
    /// 最新行から何行さかのぼっているか。0なら追従する。
    pub scroll: usize,
    pub column: u16,
    pub ended: Option<String>,
}

impl LogView {
    pub fn visible(&self) -> Vec<&LogLine> {
        self.lines
            .iter()
            .filter(|line| self.matches(line))
            .collect()
    }

    fn matches(&self, line: &LogLine) -> bool {
        contains(&line.text, &self.filter)
    }

    fn append(&mut self, lines: Vec<LogLine>) {
        for line in lines {
            if self.scroll > 0 && self.matches(&line) {
                self.scroll += 1;
            }
            self.lines.push_back(line);
            if self.lines.len() > MAX_LOG_LINES {
                self.lines.pop_front();
            }
        }
    }

    fn scroll_by(&mut self, delta: isize) {
        let max = self.visible().len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(max);
    }
}

#[derive(Debug)]
pub enum Modal {
    Help,
    /// 一覧では短く表示しているコマンドの全文。
    Process {
        title: String,
        command: String,
    },
    Confirm {
        message: String,
        command: Command,
    },
}

#[derive(Debug)]
pub struct Notice {
    pub text: String,
    pub is_error: bool,
    at: Instant,
}

pub struct App {
    pub system: Option<SystemSnapshot>,
    pub samples: VecDeque<Sample>,
    pub hosts: Vec<Host>,
    containers: HashMap<ContainerKey, Container>,
    pub container_list: ListState<ContainerKey>,
    pub process_list: ListState<u32>,
    pub show_stopped: bool,
    /// プロセス一覧を親子関係のツリーで表示する。
    pub is_tree: bool,
    /// プロセスの種類をNerd Fontsのアイコンで示す。
    pub has_icons: bool,
    /// プロセス一覧とグラフに反映するコンテナ。一覧でカーソルを動かすと追従する。
    pub linked: Option<ContainerKey>,
    /// 低いペインでの常時表示。
    pub is_dock: bool,
    /// ユーザーの操作で選んだコンテナか。falseの間は、負荷の高いコンテナを自動で選ぶ。
    pub is_pinned: bool,
    /// 全画面でEscを押し、コンテナに絞らずホスト全体を見ている状態。
    shows_whole_host: bool,
    auto_linked: Option<Instant>,
    pub top: Option<(ContainerKey, Result<TopTable, String>)>,
    top_requested: Option<Instant>,
    pub focus: Panel,
    pub expanded: bool,
    pub frozen: bool,
    pub filtering: bool,
    pub window: u64,
    pub modal: Option<Modal>,
    pub logs: Option<LogView>,
    pub notice: Option<Notice>,
    /// 直前に描画したパネルの位置。マウス操作の判定に使う。
    pub areas: Vec<(Panel, Rect)>,
    pub first_rows: HashMap<Panel, usize>,
    log_sessions: u64,
}

impl App {
    pub fn new(hosts: Vec<String>, show_stopped: bool) -> Self {
        let focus = if hosts.is_empty() {
            Panel::Processes
        } else {
            Panel::Containers
        };
        Self {
            system: None,
            samples: VecDeque::new(),
            hosts: hosts
                .into_iter()
                .map(|name| Host {
                    name,
                    status: HostStatus::Connecting,
                })
                .collect(),
            containers: HashMap::new(),
            container_list: ListState::new(),
            process_list: ListState::new(),
            show_stopped,
            is_tree: false,
            has_icons: true,
            linked: None,
            is_dock: false,
            is_pinned: false,
            shows_whole_host: false,
            auto_linked: None,
            top: None,
            top_requested: None,
            focus,
            expanded: false,
            frozen: false,
            filtering: false,
            window: 60,
            modal: None,
            logs: None,
            notice: None,
            areas: Vec::new(),
            first_rows: HashMap::new(),
            log_sessions: 0,
        }
    }

    pub fn has_docker(&self) -> bool {
        !self.hosts.is_empty()
    }

    pub fn has_temperatures(&self) -> bool {
        self.system.as_ref().is_some_and(|s| !s.temps.is_empty())
    }

    pub fn container_counts(&self, host: usize) -> (usize, usize) {
        let of_host = || self.containers.values().filter(|c| c.key.host == host);
        (
            of_host().filter(|c| c.is_running()).count(),
            of_host().count(),
        )
    }

    pub fn alerts(&self) -> Vec<String> {
        let mut alerts: Vec<_> = self
            .containers
            .values()
            .filter_map(|c| Some(format!("{} {}", c.summary.name, c.alert()?)))
            .collect();
        alerts.sort();
        let down = self
            .hosts
            .iter()
            .filter(|host| matches!(host.status, HostStatus::Down(_)))
            .map(|host| format!("docker {} is down", host.name));
        down.chain(alerts).collect()
    }

    pub fn linked_container(&self) -> Option<&Container> {
        self.containers.get(self.linked.as_ref()?)
    }

    pub fn container_name(&self, id: &str) -> Option<&str> {
        self.containers
            .values()
            .find(|c| c.key.id == id)
            .map(|c| c.summary.name.as_str())
    }

    pub fn visible_containers(&self) -> Vec<&Container> {
        let list = &self.container_list;
        let mut rows: Vec<_> = self
            .containers
            .values()
            .filter(|c| self.show_stopped || c.is_running())
            .filter(|c| {
                contains(&c.summary.name, &list.filter) || contains(&c.summary.image, &list.filter)
            })
            .collect();
        rows.sort_by(|a, b| {
            let ordering = match list.sort.by {
                SortBy::Cpu | SortBy::Pid => a.cpu().total_cmp(&b.cpu()),
                SortBy::Memory => a.mem().cmp(&b.mem()),
                SortBy::Name => a.summary.name.cmp(&b.summary.name),
                SortBy::Uptime => a.summary.created.cmp(&b.summary.created),
            };
            list.sort
                .apply(ordering)
                .then_with(|| a.summary.name.cmp(&b.summary.name))
                .then_with(|| a.key.id.cmp(&b.key.id))
        });
        rows
    }

    pub fn visible_processes(&self) -> Vec<ProcessRow<'_>> {
        let list = &self.process_list;
        let linked = self.linked.as_ref().map(|key| key.id.as_str());
        let in_scope = self
            .system
            .iter()
            .flat_map(|s| &s.processes)
            .filter(|p| linked.is_none() || p.container_id.as_deref() == linked);
        let is_match = |p: &&ProcessInfo| {
            contains(&p.command, &list.filter)
                || contains(&p.name, &list.filter)
                || p.pid.to_string() == list.filter
        };
        if !self.is_tree {
            let mut rows: Vec<_> = in_scope.filter(is_match).collect();
            rows.sort_by(|a, b| self.compare_processes((a, a.cpu, a.mem), (b, b.cpu, b.mem)));
            return rows
                .into_iter()
                .map(|process| ProcessRow {
                    prefix: String::new(),
                    process,
                })
                .collect();
        }

        // 絞り込みに一致した行がどこから起動されたか分かるように、祖先も残す。
        // 負荷の高い枝を上に出すため、並び替えには子孫を含めた合計を使う
        let by_pid: HashMap<_, _> = in_scope.map(|p| (p.pid, p)).collect();
        let mut totals: HashMap<u32, (f64, u64)> = HashMap::new();
        for process in by_pid.values().copied().filter(is_match) {
            let mut current = Some(process);
            for _ in 0..by_pid.len() {
                let Some(ancestor) = current else { break };
                let total = totals.entry(ancestor.pid).or_default();
                total.0 += process.cpu;
                total.1 += process.mem;
                current = by_pid.get(&ancestor.parent).copied();
            }
        }
        let mut rows: Vec<_> = totals
            .iter()
            .map(|(pid, (cpu, mem))| (by_pid[pid], *cpu, *mem))
            .collect();
        rows.sort_by(|a, b| self.compare_processes(*a, *b));
        let nodes: Vec<_> = rows.iter().map(|(p, ..)| (p.pid, p.parent)).collect();
        tree::arrange(&nodes)
            .into_iter()
            .map(|(index, prefix)| ProcessRow {
                prefix,
                process: rows[index].0,
            })
            .collect()
    }

    fn compare_processes(
        &self,
        (a, a_cpu, a_mem): (&ProcessInfo, f64, u64),
        (b, b_cpu, b_mem): (&ProcessInfo, f64, u64),
    ) -> Ordering {
        let sort = &self.process_list.sort;
        let ordering = match sort.by {
            SortBy::Cpu => a_cpu.total_cmp(&b_cpu),
            SortBy::Memory => a_mem.cmp(&b_mem),
            SortBy::Name => a.summary.cmp(&b.summary),
            SortBy::Pid => a.pid.cmp(&b.pid),
            SortBy::Uptime => a.uptime.cmp(&b.uptime),
        };
        sort.apply(ordering).then_with(|| a.pid.cmp(&b.pid))
    }

    /// コンテナのプロセスがホストから見えないとき（Docker DesktopのVMやリモートホスト）に、
    /// 代わりに表示する`docker top`の結果。
    pub fn top_fallback(&self) -> Option<&Result<TopTable, String>> {
        let linked = self.linked.as_ref()?;
        if self.host_sees_linked_processes() {
            return None;
        }
        self.top
            .as_ref()
            .filter(|(key, _)| key == linked)
            .map(|(_, result)| result)
    }

    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::Notice { text, is_error } => self.notify(text, is_error),
            Event::Logs { session, lines } => {
                if let Some(logs) = self.logs.as_mut().filter(|l| l.session == session) {
                    logs.append(lines);
                }
            }
            Event::LogsEnded { session, reason } => {
                if let Some(logs) = self.logs.as_mut().filter(|l| l.session == session) {
                    logs.ended = Some(reason);
                }
            }
            _ if self.frozen => {}
            Event::System(snapshot) => self.on_system(*snapshot),
            Event::Containers { host, containers } => self.on_containers(host, containers),
            Event::HostDown { host, error } => {
                self.hosts[host].status = HostStatus::Down(error);
                self.containers.retain(|key, _| key.host != host);
                self.drop_missing_link();
            }
            Event::Stats { key, stats } => {
                if let Some(container) = self.containers.get_mut(&key) {
                    let now = Instant::now();
                    container.history.push_back((now, stats.clone()));
                    trim(&mut container.history, |(at, _)| *at);
                    container.stats = Some(stats);
                }
            }
            Event::Top { key, result } => {
                if self.linked.as_ref() == Some(&key) {
                    self.top = Some((key, result));
                }
            }
        }
        self.update_auto_link();
        self.sync_selections();
    }

    fn on_system(&mut self, snapshot: SystemSnapshot) {
        let percent = |used: u64, total: u64| match total {
            0 => 0.0,
            total => used as f64 / total as f64 * 100.0,
        };
        self.samples.push_back(Sample {
            at: Instant::now(),
            cpu: snapshot.cpu,
            cores: snapshot.cores.clone(),
            mem: percent(snapshot.mem_used, snapshot.mem_total),
            swap: percent(snapshot.swap_used, snapshot.swap_total),
            net_rx: snapshot.net_rx,
            net_tx: snapshot.net_tx,
            disk_read: snapshot.disk_read,
            disk_write: snapshot.disk_write,
        });
        trim(&mut self.samples, |sample| sample.at);
        self.system = Some(snapshot);
    }

    fn on_containers(&mut self, host: usize, summaries: Vec<ContainerSummary>) {
        self.hosts[host].status = HostStatus::Up;
        self.containers
            .retain(|key, _| key.host != host || summaries.iter().any(|s| s.id == key.id));
        for summary in summaries {
            let key = ContainerKey {
                host,
                id: summary.id.clone(),
            };
            let container = self
                .containers
                .entry(key.clone())
                .or_insert_with(|| Container {
                    key,
                    summary: summary.clone(),
                    stats: None,
                    history: VecDeque::new(),
                });
            container.summary = summary;
            if !container.is_running() {
                container.stats = None;
            }
        }
        self.drop_missing_link();
    }

    fn drop_missing_link(&mut self) {
        if self.linked.is_some() && self.linked_container().is_none() {
            self.release_link();
        }
    }

    fn link(&mut self, key: Option<ContainerKey>) {
        if self.linked == key {
            return;
        }
        self.linked = key;
        self.top = None;
        self.top_requested = None;
        self.process_list.selection = Selection::default();
    }

    fn link_selected(&mut self) {
        if let Some(key) = self.selected_container().map(|c| c.key.clone()) {
            self.link(Some(key));
            self.is_pinned = true;
            self.shows_whole_host = false;
        }
    }

    /// 操作の途中で自動選択が対象を変えないようにする。
    fn pin(&mut self) {
        self.is_pinned = self.linked.is_some();
    }

    fn unlink(&mut self) {
        self.shows_whole_host = !self.is_dock;
        self.release_link();
    }

    fn release_link(&mut self) {
        self.link(None);
        self.is_pinned = false;
        self.auto_linked = None;
        self.update_auto_link();
    }

    fn update_auto_link(&mut self) {
        if self.is_pinned || self.frozen {
            return;
        }
        if self.shows_whole_host && !self.is_dock {
            self.link(None);
            return;
        }
        let containers = self.visible_containers();
        let mut running = containers.iter().filter(|c| c.is_running());
        let is_warming_up = running.clone().any(|c| c.stats.is_none());
        let measured = running
            .clone()
            .filter(|c| c.stats.is_some())
            .max_by(|a, b| a.cpu().total_cmp(&b.cpu()));
        let Some(busiest) = measured.or_else(|| running.next()) else {
            self.link(None);
            return;
        };
        let current = self.linked_container().filter(|c| c.is_running());
        // 負荷が近いコンテナの間で表示が頻繁に入れ替わらないようにする。
        // 起動直後は計測値が揃うまで、揃った分だけで選び直し続ける
        let stays = current.is_some_and(|c| {
            c.key == busiest.key
                || self.auto_linked.is_some_and(|at| {
                    at.elapsed() < AUTO_LINK_INTERVAL || busiest.cpu() < c.cpu() + AUTO_LINK_MARGIN
                })
        });
        let key = busiest.key.clone();
        if !stays {
            self.link(Some(key));
            self.auto_linked = (!is_warming_up).then(Instant::now);
        } else if self.auto_linked.is_none() && !is_warming_up {
            self.auto_linked = Some(Instant::now());
        }
    }

    pub fn set_dock(&mut self, is_dock: bool) {
        if self.is_dock != is_dock {
            self.is_dock = is_dock;
            self.update_auto_link();
            self.sync_selections();
        }
    }

    fn container_keys(&self) -> Vec<ContainerKey> {
        self.visible_containers()
            .iter()
            .map(|c| c.key.clone())
            .collect()
    }

    fn process_keys(&self) -> Vec<u32> {
        match self.top_fallback() {
            Some(Ok(top)) => (0..self.filtered_top(top).len() as u32).collect(),
            Some(Err(_)) => Vec::new(),
            None => self.visible_processes().iter().map(|p| p.pid).collect(),
        }
    }

    /// 表示する行と、ツリー表示の罫線。
    pub fn filtered_top<'a>(&self, top: &'a TopTable) -> Vec<(String, &'a Vec<String>)> {
        let is_match = |row: &Vec<String>| contains(&row.join(" "), &self.process_list.filter);
        let number = |row: &Vec<String>, title| {
            let column = top.titles.iter().position(|t| t == title)?;
            row.get(column)?.parse::<u32>().ok()
        };
        let nodes: Option<Vec<_>> = top
            .rows
            .iter()
            .map(|row| Some((number(row, "PID")?, number(row, "PPID")?)))
            .collect();
        let Some(nodes) = nodes.filter(|_| self.is_tree) else {
            let rows = top.rows.iter().filter(|row| is_match(row));
            return rows.map(|row| (String::new(), row)).collect();
        };
        let mut is_shown: Vec<_> = top.rows.iter().map(is_match).collect();
        for mut index in 0..nodes.len() {
            while is_shown[index] {
                let parent = nodes.iter().position(|(pid, _)| *pid == nodes[index].1);
                match parent.filter(|parent| !is_shown[*parent]) {
                    Some(parent) => {
                        is_shown[parent] = true;
                        index = parent;
                    }
                    None => break,
                }
            }
        }
        let shown: Vec<_> = (0..nodes.len()).filter(|index| is_shown[*index]).collect();
        let nodes: Vec<_> = shown.iter().map(|index| nodes[*index]).collect();
        tree::arrange(&nodes)
            .into_iter()
            .map(|(index, prefix)| (prefix, &top.rows[shown[index]]))
            .collect()
    }

    fn sync_selections(&mut self) {
        let keys = self.container_keys();
        if let Some(key) = &self.linked {
            self.container_list.selection.pin(key.clone());
        }
        self.container_list.selection.sync(&keys);
        let keys = self.process_keys();
        self.process_list.selection.sync(&keys);
    }

    fn notify(&mut self, text: String, is_error: bool) {
        self.notice = Some(Notice {
            text,
            is_error,
            at: Instant::now(),
        });
    }

    pub fn on_tick(&mut self) -> Option<Command> {
        if self
            .notice
            .as_ref()
            .is_some_and(|n| n.at.elapsed() > NOTICE_TTL)
        {
            self.notice = None;
        }
        let key = self
            .linked_container()
            .filter(|c| c.is_running())?
            .key
            .clone();
        let is_due = self
            .top_requested
            .is_none_or(|at| at.elapsed() >= TOP_INTERVAL);
        if self.frozen || !is_due || self.host_sees_linked_processes() {
            return None;
        }
        self.top_requested = Some(Instant::now());
        Some(Command::FetchTop(key))
    }

    fn host_sees_linked_processes(&self) -> bool {
        self.linked.as_ref().is_some_and(|key| {
            self.system
                .iter()
                .flat_map(|s| &s.processes)
                .any(|p| p.container_id.as_ref() == Some(&key.id))
        })
    }

    pub fn on_key(&mut self, key: KeyEvent) -> Option<Command> {
        let is_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if is_ctrl && key.code == KeyCode::Char('c') {
            return Some(Command::Quit);
        }
        let was_listed = self.is_linked_listed();
        let command = if self.modal.is_some() {
            self.on_modal_key(key.code)
        } else if self.filtering {
            self.on_filter_key(key.code, is_ctrl);
            None
        } else if self.logs.is_some() {
            self.on_log_key(key.code)
        } else {
            self.on_main_key(key.code)
        };
        self.sync_selections();
        // 再起動などで一時的に消えたときは戻るのを待ち、絞り込みで外れたときだけ隣へ移る
        if was_listed && self.linked.is_some() && !self.is_linked_listed() {
            self.link_selected();
            self.sync_selections();
        }
        command
    }

    fn is_linked_listed(&self) -> bool {
        self.linked
            .as_ref()
            .is_some_and(|key| self.visible_containers().iter().any(|c| &c.key == key))
    }

    fn on_modal_key(&mut self, code: KeyCode) -> Option<Command> {
        match self.modal.take()? {
            Modal::Help | Modal::Process { .. } => None,
            Modal::Confirm { command, .. } if matches!(code, KeyCode::Char('y' | 'Y')) => {
                Some(command)
            }
            Modal::Confirm { message, command } => {
                if !matches!(code, KeyCode::Char('n' | 'N' | 'q') | KeyCode::Esc) {
                    self.modal = Some(Modal::Confirm { message, command });
                }
                None
            }
        }
    }

    pub fn active_filter(&mut self) -> &mut String {
        match (&mut self.logs, self.focus) {
            (Some(logs), _) => &mut logs.filter,
            (None, Panel::Containers) => &mut self.container_list.filter,
            _ => &mut self.process_list.filter,
        }
    }

    fn on_filter_key(&mut self, code: KeyCode, is_ctrl: bool) {
        match code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                self.active_filter().clear();
                self.filtering = false;
            }
            KeyCode::Backspace => {
                self.active_filter().pop();
            }
            KeyCode::Char('u') if is_ctrl => self.active_filter().clear(),
            KeyCode::Char(c) if !is_ctrl => self.active_filter().push(c),
            _ => {}
        }
        if let Some(logs) = &mut self.logs {
            logs.scroll = 0;
        }
    }

    fn on_log_key(&mut self, code: KeyCode) -> Option<Command> {
        let logs = self.logs.as_mut()?;
        match code {
            KeyCode::Esc if !logs.filter.is_empty() => {
                logs.filter.clear();
                logs.scroll = 0;
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                self.logs = None;
                return Some(Command::CloseLogs);
            }
            KeyCode::Up | KeyCode::Char('k') => logs.scroll_by(1),
            KeyCode::Down | KeyCode::Char('j') => logs.scroll_by(-1),
            KeyCode::PageUp => logs.scroll_by(PAGE),
            KeyCode::PageDown => logs.scroll_by(-PAGE),
            KeyCode::Home | KeyCode::Char('g') => logs.scroll_by(isize::MAX),
            KeyCode::End | KeyCode::Char('G') => logs.scroll = 0,
            KeyCode::Left | KeyCode::Char('h') => logs.column = logs.column.saturating_sub(8),
            KeyCode::Right | KeyCode::Char('l') => logs.column = logs.column.saturating_add(8),
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            _ => {}
        }
        None
    }

    fn on_main_key(&mut self, code: KeyCode) -> Option<Command> {
        match code {
            KeyCode::Char('q') => return Some(Command::Quit),
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            KeyCode::Tab => self.cycle_focus(1),
            KeyCode::BackTab => self.cycle_focus(-1),
            KeyCode::Char('e') => self.expanded = !self.expanded,
            KeyCode::Char('f') => self.frozen = !self.frozen,
            KeyCode::Char('t') => self.is_tree = !self.is_tree,
            KeyCode::Char('+' | '=') => self.window = (self.window / 2).max(MIN_WINDOW),
            KeyCode::Char('-') => self.window = (self.window * 2).min(MAX_WINDOW),
            KeyCode::Esc => self.back(),
            _ => {
                return match self.focus {
                    Panel::Containers => self.on_container_key(code),
                    Panel::Processes => self.on_process_key(code),
                    _ => None,
                };
            }
        }
        None
    }

    fn back(&mut self) {
        let is_table = matches!(self.focus, Panel::Containers | Panel::Processes);
        if is_table && !self.active_filter().is_empty() {
            self.active_filter().clear();
        } else if self.expanded {
            self.expanded = false;
        } else {
            self.unlink();
        }
    }

    fn panels(&self) -> Vec<Panel> {
        let mut panels = Vec::new();
        if self.has_docker() {
            panels.push(Panel::Containers);
        }
        panels.push(Panel::Processes);
        if self.is_dock {
            return panels;
        }
        panels.extend([
            Panel::Cpu,
            Panel::Memory,
            Panel::Network,
            Panel::Disk,
            Panel::Usage,
        ]);
        if self.has_temperatures() {
            panels.push(Panel::Temperature);
        }
        if !self.expanded {
            panels.retain(|panel| self.areas.iter().any(|(shown, _)| shown == panel));
        }
        panels
    }

    fn cycle_focus(&mut self, step: isize) {
        let panels = self.panels();
        if panels.is_empty() {
            return;
        }
        let current = panels.iter().position(|p| *p == self.focus).unwrap_or(0) as isize;
        self.focus = panels[(current + step).rem_euclid(panels.len() as isize) as usize];
    }

    fn on_list_key(&mut self, code: KeyCode) {
        let delta = match code {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -PAGE,
            KeyCode::PageDown => PAGE,
            KeyCode::Home | KeyCode::Char('g') => isize::MIN,
            KeyCode::End | KeyCode::Char('G') => isize::MAX,
            KeyCode::Char('/') => {
                self.filtering = true;
                return;
            }
            _ => return,
        };
        self.move_selection(self.focus, delta);
    }

    fn move_selection(&mut self, panel: Panel, delta: isize) {
        match panel {
            Panel::Containers => {
                let keys = self.container_keys();
                self.container_list.selection.move_by(delta, &keys);
                self.link_selected();
            }
            Panel::Processes => {
                self.pin();
                let keys = self.process_keys();
                self.process_list.selection.move_by(delta, &keys);
            }
            _ => {}
        }
    }

    fn selected_container(&self) -> Option<&Container> {
        let index = self.container_list.selection.index();
        self.visible_containers().get(index).copied()
    }

    fn on_container_key(&mut self, code: KeyCode) -> Option<Command> {
        match code {
            KeyCode::Char('c') => self.container_list.sort.choose(SortBy::Cpu),
            KeyCode::Char('m') => self.container_list.sort.choose(SortBy::Memory),
            KeyCode::Char('n') => self.container_list.sort.choose(SortBy::Name),
            KeyCode::Char('u') => self.container_list.sort.choose(SortBy::Uptime),
            KeyCode::Char('a') => self.show_stopped = !self.show_stopped,
            KeyCode::Enter => {
                let key = &self.selected_container()?.key;
                let can_unlink = self.is_pinned || !self.is_dock;
                if can_unlink && self.linked.as_ref() == Some(key) {
                    self.unlink();
                } else {
                    self.link_selected();
                }
            }
            KeyCode::Char('l') | KeyCode::Right => return self.open_logs(),
            KeyCode::Char('s') => {
                let action = if self.selected_container()?.is_running() {
                    ContainerAction::Stop
                } else {
                    ContainerAction::Start
                };
                return self.request_action(action);
            }
            KeyCode::Char('r') => return self.request_action(ContainerAction::Restart),
            KeyCode::Char('D') => return self.request_action(ContainerAction::Remove),
            _ => self.on_list_key(code),
        }
        None
    }

    fn open_logs(&mut self) -> Option<Command> {
        let container = self.selected_container()?;
        let (key, name) = (container.key.clone(), container.summary.name.clone());
        self.log_sessions += 1;
        self.logs = Some(LogView {
            session: self.log_sessions,
            name,
            lines: VecDeque::new(),
            filter: String::new(),
            scroll: 0,
            column: 0,
            ended: None,
        });
        Some(Command::OpenLogs {
            key,
            session: self.log_sessions,
        })
    }

    fn request_action(&mut self, action: ContainerAction) -> Option<Command> {
        self.pin();
        let container = self.selected_container()?;
        let name = container.summary.name.clone();
        let is_running = container.is_running();
        let command = Command::Container {
            key: container.key.clone(),
            name: name.clone(),
            action,
        };
        if action == ContainerAction::Start {
            return Some(command);
        }
        let mut message = format!("{} container {name}?", action.verb());
        if action == ContainerAction::Remove && is_running {
            message.push_str(" It is still running.");
        }
        self.modal = Some(Modal::Confirm { message, command });
        None
    }

    fn on_process_key(&mut self, code: KeyCode) -> Option<Command> {
        match code {
            KeyCode::Char('c') => self.process_list.sort.choose(SortBy::Cpu),
            KeyCode::Char('m') => self.process_list.sort.choose(SortBy::Memory),
            KeyCode::Char('n') => self.process_list.sort.choose(SortBy::Name),
            KeyCode::Char('p') => self.process_list.sort.choose(SortBy::Pid),
            KeyCode::Char('u') => self.process_list.sort.choose(SortBy::Uptime),
            KeyCode::Enter => self.show_process(),
            KeyCode::Char('x') => self.request_kill(KillSignal::Term),
            KeyCode::Char('X') => self.request_kill(KillSignal::Kill),
            _ => self.on_list_key(code),
        }
        None
    }

    fn show_process(&mut self) {
        self.pin();
        let index = self.process_list.selection.index();
        let details = match self.top_fallback() {
            Some(Ok(top)) => self.filtered_top(top).get(index).map(|(_, row)| {
                let pid = top.titles.iter().position(|title| title == "PID");
                let pid = pid.and_then(|column| row.get(column));
                let command = row.last().cloned().unwrap_or_default();
                (pid.cloned().unwrap_or_default(), command)
            }),
            Some(Err(_)) => None,
            None => self
                .visible_processes()
                .get(index)
                .map(|p| (format!("{} {}", p.pid, p.user), p.command.clone())),
        };
        self.modal = details.map(|(pid, command)| Modal::Process {
            title: format!("PID {pid}"),
            command,
        });
    }

    fn request_kill(&mut self, signal: KillSignal) {
        self.pin();
        if self.top_fallback().is_some() {
            self.notify("these processes run on another host".into(), true);
            return;
        }
        let index = self.process_list.selection.index();
        let Some(process) = self
            .visible_processes()
            .get(index)
            .map(|p| p.process.clone())
        else {
            return;
        };
        self.modal = Some(Modal::Confirm {
            message: format!("send {signal:?} to {} (pid {})?", process.name, process.pid),
            command: Command::Kill(KillRequest {
                pid: process.pid,
                start_time: process.start_time,
                name: process.name,
                signal,
            }),
        });
    }

    pub fn on_mouse(&mut self, mouse: MouseEvent) {
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return,
        };
        if self.modal.is_some() || self.filtering {
            return;
        }
        if let Some(logs) = &mut self.logs {
            logs.scroll_by(-delta);
            return;
        }
        let position = Position::new(mouse.column, mouse.row);
        let Some((panel, area)) = self.areas.iter().find(|(_, area)| area.contains(position))
        else {
            return;
        };
        let (panel, area) = (*panel, *area);
        if delta != 0 {
            self.move_selection(panel, delta);
            return;
        }
        self.focus = panel;
        // 常時表示では、見出しを枠線の上に重ねている
        let first_row = area.y + if self.is_dock { 1 } else { 2 };
        let Some(row) = mouse.row.checked_sub(first_row) else {
            return;
        };
        if mouse.row + 1 < area.bottom() {
            let index = self.first_rows.get(&panel).copied().unwrap_or(0) + row as usize;
            match panel {
                Panel::Containers => {
                    let keys = self.container_keys();
                    if index < keys.len() {
                        self.container_list.selection.select(index, &keys);
                        self.link_selected();
                    }
                }
                Panel::Processes => {
                    let keys = self.process_keys();
                    if index < keys.len() {
                        self.pin();
                        self.process_list.selection.select(index, &keys);
                    }
                }
                _ => {}
            }
        }
    }
}

/// 「Exited (1) 3 minutes ago」を「exited (1) 3m ago」に縮める。
fn shorten_age(status: &str) -> String {
    let mut text = status.to_lowercase();
    for (long, short) in [
        ("about a minute", "1m"),
        ("about an hour", "1h"),
        ("less than a second", "1s"),
        (" seconds", "s"),
        (" second", "s"),
        (" minutes", "m"),
        (" hours", "h"),
    ] {
        text = text.replace(long, short);
    }
    text
}

fn contains(text: &str, filter: &str) -> bool {
    filter.is_empty() || text.to_lowercase().contains(&filter.to_lowercase())
}

fn trim<T>(items: &mut VecDeque<T>, at: impl Fn(&T) -> Instant) {
    let limit = Duration::from_secs(MAX_WINDOW + 5);
    while items.front().is_some_and(|item| at(item).elapsed() > limit) {
        items.pop_front();
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn app() -> App {
        let mut app = App::new(vec!["local".into()], false);
        app.on_event(Event::Containers {
            host: 0,
            containers: vec![
                container("web", "running"),
                container("db", "running"),
                container("old", "exited"),
            ],
        });
        app.on_event(Event::Stats {
            key: key("web"),
            stats: ContainerStats {
                cpu: 50.0,
                ..Default::default()
            },
        });
        app.on_event(Event::System(Box::new(SystemSnapshot {
            cpu: 10.0,
            cores: vec![10.0; 4],
            processes: vec![
                process(1, "init", None),
                process(2, "nginx", Some("web")),
                process(3, "bash", None),
            ],
            ..Default::default()
        })));
        app
    }

    fn container(id: &str, state: &str) -> ContainerSummary {
        ContainerSummary {
            id: id.into(),
            name: id.into(),
            image: "image".into(),
            state: state.into(),
            status: String::new(),
            created: 0,
        }
    }

    fn process(pid: u32, name: &str, container_id: Option<&str>) -> ProcessInfo {
        ProcessInfo {
            pid,
            start_time: 100,
            name: name.into(),
            command: name.into(),
            summary: name.into(),
            container_id: container_id.map(str::to_string),
            ..Default::default()
        }
    }

    fn key(id: &str) -> ContainerKey {
        ContainerKey {
            host: 0,
            id: id.into(),
        }
    }

    pub fn press(app: &mut App, code: KeyCode) -> Option<Command> {
        app.on_key(KeyEvent::from(code))
    }

    fn pids(app: &App) -> Vec<u32> {
        app.visible_processes().iter().map(|p| p.pid).collect()
    }

    #[test]
    fn highlighted_container_is_linked_from_the_start() {
        for is_dock in [false, true] {
            let mut app = App::new(vec!["local".into()], false);
            app.set_dock(is_dock);
            app.on_event(Event::Containers {
                host: 0,
                containers: vec![container("a", "running"), container("b", "running")],
            });
            assert_eq!(app.linked, Some(key("a")));
            app.on_event(Event::Stats {
                key: key("b"),
                stats: ContainerStats {
                    cpu: 50.0,
                    ..Default::default()
                },
            });
            assert_eq!(app.linked, Some(key("b")));
            assert_eq!(app.selected_container().unwrap().key, key("b"));
        }
    }

    #[test]
    fn whole_host_view_lasts_until_the_cursor_moves() {
        let mut app = app();
        press(&mut app, KeyCode::Esc);
        app.on_event(Event::Stats {
            key: key("db"),
            stats: ContainerStats {
                cpu: 90.0,
                ..Default::default()
            },
        });
        assert_eq!(app.linked, None);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.linked, Some(key("web")));
    }

    #[test]
    fn enter_toggles_the_link_to_the_container_processes() {
        let mut app = app();
        press(&mut app, KeyCode::Enter);
        assert_eq!(pids(&app), [1, 2, 3]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(pids(&app), [2]);
        assert_eq!(app.on_tick(), None);
    }

    #[test]
    fn moving_the_cursor_switches_the_linked_container() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        assert_eq!(app.linked, Some(key("db")));
        press(&mut app, KeyCode::Up);
        assert_eq!(app.linked, Some(key("web")));
        assert_eq!(pids(&app), [2]);
        press(&mut app, KeyCode::Esc);
        assert_eq!(pids(&app), [1, 2, 3]);
    }

    #[test]
    fn linked_container_stays_selected_when_the_order_changes() {
        let mut app = app();
        press(&mut app, KeyCode::Up);
        app.on_event(Event::Stats {
            key: key("db"),
            stats: ContainerStats {
                cpu: 90.0,
                ..Default::default()
            },
        });
        assert_eq!(app.selected_container().unwrap().key, key("web"));
        assert_eq!(app.linked, Some(key("web")));
    }

    #[test]
    fn link_survives_a_restart_but_follows_the_filter() {
        let mut app = app();
        press(&mut app, KeyCode::Up);
        for state in ["exited", "running"] {
            app.on_event(Event::Containers {
                host: 0,
                containers: vec![container("web", state), container("db", "running")],
            });
            assert_eq!(app.linked, Some(key("web")));
        }
        assert_eq!(app.selected_container().unwrap().key, key("web"));

        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.linked, Some(key("db")));
    }

    #[test]
    fn dock_follows_the_busiest_container_until_the_user_picks_one() {
        let mut app = app();
        app.set_dock(true);
        assert_eq!(app.linked, Some(key("web")));
        let idle = ContainerStats::default();
        app.on_event(Event::Stats {
            key: key("db"),
            stats: idle,
        });

        let busy = |cpu| ContainerStats {
            cpu,
            ..Default::default()
        };
        app.auto_linked = Some(Instant::now() - AUTO_LINK_INTERVAL);
        app.on_event(Event::Stats {
            key: key("db"),
            stats: busy(52.0),
        });
        assert_eq!(app.linked, Some(key("web")));
        app.on_event(Event::Stats {
            key: key("db"),
            stats: busy(90.0),
        });
        assert_eq!(app.linked, Some(key("db")));

        press(&mut app, KeyCode::Down);
        app.auto_linked = Some(Instant::now() - AUTO_LINK_INTERVAL);
        app.on_event(Event::Stats {
            key: key("db"),
            stats: busy(200.0),
        });
        assert_eq!(app.linked, Some(key("web")));

        press(&mut app, KeyCode::Esc);
        assert_eq!(app.linked, Some(key("db")));
        app.set_dock(false);
        assert_eq!(app.linked, Some(key("db")));
    }

    #[test]
    fn dock_does_not_switch_containers_while_confirming_a_kill() {
        let mut app = app();
        app.set_dock(true);
        app.focus = Panel::Processes;
        press(&mut app, KeyCode::Char('x'));
        app.auto_linked = Some(Instant::now() - AUTO_LINK_INTERVAL);
        app.on_event(Event::Stats {
            key: key("db"),
            stats: ContainerStats {
                cpu: 200.0,
                ..Default::default()
            },
        });
        assert_eq!(app.linked, Some(key("web")));
    }

    #[test]
    fn only_unexpected_states_raise_an_alert() {
        let alert = |state: &str, status: &str| {
            let mut app = App::new(vec!["local".into()], false);
            let mut summary = container("job", state);
            summary.status = status.into();
            app.on_event(Event::Containers {
                host: 0,
                containers: vec![summary],
            });
            app.alerts().pop()
        };
        assert_eq!(
            alert("exited", "Exited (1) 3 minutes ago").as_deref(),
            Some("job exited (1) 3m ago")
        );
        assert_eq!(
            alert("exited", "Exited (1) About an hour ago").as_deref(),
            Some("job exited (1) 1h ago")
        );
        assert_eq!(
            alert("running", "Up 2 hours (unhealthy)").as_deref(),
            Some("job unhealthy")
        );
        assert_eq!(alert("running", "Up 2 hours (healthy)"), None);
        assert_eq!(alert("exited", "Exited (0) 3 minutes ago"), None);
        assert_eq!(alert("exited", "Exited (137) 3 minutes ago"), None);
        assert_eq!(alert("exited", "Exited (1) 5 weeks ago"), None);
    }

    #[test]
    fn enter_shows_the_full_command_of_the_selected_process() {
        let mut app = app();
        app.focus = Panel::Processes;
        app.system.as_mut().unwrap().processes[1].command = "/usr/sbin/nginx -g x".into();
        press(&mut app, KeyCode::Enter);
        let Some(Modal::Process { command, .. }) = &app.modal else {
            panic!("details were not shown");
        };
        assert_eq!(command, "/usr/sbin/nginx -g x");
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(app.linked.is_some());
    }

    fn tree_app() -> App {
        let mut app = app();
        press(&mut app, KeyCode::Esc);
        app.focus = Panel::Processes;
        let child = |pid, parent, name, cpu| ProcessInfo {
            parent,
            cpu,
            ..process(pid, name, None)
        };
        app.system.as_mut().unwrap().processes = vec![
            child(1, 0, "init", 0.0),
            child(2, 1, "idle", 5.0),
            child(3, 1, "shell", 0.0),
            child(4, 3, "build", 90.0),
        ];
        app
    }

    #[test]
    fn tree_puts_the_busiest_branch_first() {
        let mut app = tree_app();
        assert_eq!(pids(&app), [4, 2, 1, 3]);
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(pids(&app), [1, 3, 4, 2]);
        let prefixes: Vec<_> = app
            .visible_processes()
            .into_iter()
            .map(|row| row.prefix)
            .collect();
        assert_eq!(prefixes, ["", "├ ", "│ └ ", "└ "]);
    }

    #[test]
    fn filtered_tree_keeps_the_ancestors() {
        let mut app = tree_app();
        app.is_tree = true;
        app.process_list.filter = "build".into();
        assert_eq!(pids(&app), [1, 3, 4]);

        let row =
            |pid: &str, parent: &str, name: &str| vec![pid.into(), parent.into(), name.into()];
        let top = TopTable {
            titles: ["PID", "PPID", "COMMAND"].map(String::from).into(),
            rows: vec![
                row("4", "3", "build"),
                row("2", "3", "idle"),
                row("3", "99", "sh"),
            ],
        };
        let shown: Vec<_> = app
            .filtered_top(&top)
            .into_iter()
            .map(|(prefix, row)| format!("{prefix}{}", row[2]))
            .collect();
        assert_eq!(shown, ["sh", "└ build"]);
    }

    #[test]
    fn docker_top_is_used_when_the_host_cannot_see_the_processes() {
        let mut app = app();
        press(&mut app, KeyCode::Down);
        assert_eq!(app.on_tick(), Some(Command::FetchTop(key("db"))));
        assert_eq!(app.on_tick(), None);

        let table = TopTable {
            titles: vec!["PID".into()],
            rows: vec![vec!["1".into()]],
        };
        app.on_event(Event::Top {
            key: key("db"),
            result: Ok(table),
        });
        assert!(app.top_fallback().is_some());

        app.focus = Panel::Processes;
        press(&mut app, KeyCode::Char('x'));
        assert!(app.modal.is_none());
    }

    #[test]
    fn link_moves_to_another_container_when_it_is_removed() {
        let mut app = app();
        press(&mut app, KeyCode::Up);
        app.on_event(Event::Containers {
            host: 0,
            containers: vec![container("db", "running")],
        });
        assert_eq!(app.linked, Some(key("db")));
    }

    #[test]
    fn stopped_containers_are_hidden_until_requested() {
        let mut app = app();
        assert_eq!(app.visible_containers().len(), 2);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.visible_containers().len(), 3);
    }

    #[test]
    fn destructive_action_runs_only_after_confirmation() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Char('D')), None);
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(press(&mut app, KeyCode::Char('n')), None);
        assert!(app.modal.is_none());

        press(&mut app, KeyCode::Char('D'));
        let expected = Command::Container {
            key: key("web"),
            name: "web".into(),
            action: ContainerAction::Remove,
        };
        assert_eq!(press(&mut app, KeyCode::Char('y')), Some(expected));
    }

    #[test]
    fn confirmed_kill_targets_the_process_shown_in_the_dialog() {
        let mut app = app();
        app.focus = Panel::Processes;
        press(&mut app, KeyCode::Char('x'));
        app.on_event(Event::System(Box::new(SystemSnapshot {
            processes: vec![process(9, "other", None)],
            ..Default::default()
        })));
        let Some(Command::Kill(request)) = press(&mut app, KeyCode::Char('y')) else {
            panic!("kill was not requested");
        };
        assert_eq!((request.pid, request.start_time), (2, 100));
    }

    #[test]
    fn typing_a_filter_does_not_trigger_shortcuts() {
        let mut app = app();
        press(&mut app, KeyCode::Char('/'));
        for c in "qD".chars() {
            assert_eq!(press(&mut app, KeyCode::Char(c)), None);
        }
        assert_eq!(app.container_list.filter, "qD");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.container_list.filter, "");
    }

    #[test]
    fn frozen_app_ignores_new_metrics() {
        let mut app = app();
        press(&mut app, KeyCode::Char('f'));
        app.on_event(Event::System(Box::default()));
        assert_eq!(pids(&app), [2]);
    }

    #[test]
    fn scrolled_logs_stay_in_place_when_lines_arrive() {
        let mut app = app();
        let Some(Command::OpenLogs { session, .. }) = press(&mut app, KeyCode::Char('l')) else {
            panic!("logs were not opened");
        };
        let lines = |count| {
            let line = LogLine {
                text: "x".into(),
                is_stderr: false,
            };
            vec![line; count]
        };
        app.on_event(Event::Logs {
            session,
            lines: lines(50),
        });
        press(&mut app, KeyCode::Up);
        app.on_event(Event::Logs {
            session,
            lines: lines(5),
        });
        app.on_event(Event::Logs {
            session: session + 1,
            lines: lines(5),
        });
        let logs = app.logs.as_ref().unwrap();
        assert_eq!((logs.lines.len(), logs.scroll), (55, 6));
    }
}
