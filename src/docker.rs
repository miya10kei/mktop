use std::{
    collections::{HashMap, VecDeque},
    ops::ControlFlow,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use bollard::{
    Docker,
    container::LogOutput,
    models::{
        ContainerCpuStats, ContainerStatsResponse, ContainerSummary as ApiContainer, EventMessage,
        HostConfig,
    },
    query_parameters::{
        EventsOptionsBuilder, ListContainersOptionsBuilder, LogsOptionsBuilder,
        RemoveContainerOptionsBuilder, StatsOptionsBuilder, TopOptionsBuilder,
    },
};
use futures_util::{FutureExt, Stream, StreamExt, stream::BoxStream};
use tokio::{
    sync::mpsc::Sender,
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::event::{Event, TopTable};

/// 一覧は変更の通知を受けて取り直す。稼働時間の表示と通知の漏れのために、定期的にも取得する。
const LIST_INTERVAL: Duration = Duration::from_secs(30);
/// 続けて届く通知を、1回の取得にまとめる時間。
const CHANGE_DELAY: Duration = Duration::from_millis(500);
const STATS_INTERVAL: Duration = Duration::from_secs(3);
const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const LOG_TAIL: &str = "500";
const LOG_BATCH: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ContainerKey {
    pub host: usize,
    pub id: String,
}

#[derive(Clone, Debug)]
pub struct ContainerSummary {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContainerStats {
    /// `docker stats`と同じく、1コアを使い切ると100%になる。
    pub cpu: f64,
    pub online_cpus: u32,
    /// 使えるコア数。`--cpus`などの割り当てがなければ、Dockerホストのコア数と同じ。
    pub cpu_limit: f64,
    pub mem: u64,
    pub mem_limit: u64,
    /// `--network host`などでは、Dockerがコンテナごとの通信量を返さないため`None`になる。
    pub net_rx: Option<f64>,
    pub net_tx: Option<f64>,
    pub disk_read: f64,
    pub disk_write: f64,
}

#[derive(Clone, Debug)]
pub struct LogLine {
    pub text: String,
    pub is_stderr: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerAction {
    Start,
    Stop,
    Restart,
    Remove,
}

impl ContainerStats {
    /// 受信と送信の合計。
    pub fn net(&self) -> Option<f64> {
        Some(self.net_rx? + self.net_tx?)
    }
}

impl ContainerAction {
    pub fn verb(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Remove => "remove",
        }
    }
}

pub struct DockerHost {
    spec: String,
    client: RwLock<Option<Docker>>,
    ps_format: AtomicUsize,
    cpu_times: Mutex<HashMap<String, CpuTimes>>,
}

impl DockerHost {
    fn client(&self) -> Result<Docker> {
        self.client
            .read()
            .unwrap()
            .clone()
            .context("docker host is not connected")
    }

    fn connect(&self) -> Result<Docker> {
        if let Ok(client) = self.client() {
            return Ok(client);
        }
        let client = match self.spec.as_str() {
            "local" => Docker::connect_with_defaults()?,
            spec => Docker::connect_with_host(spec)?,
        };
        *self.client.write().unwrap() = Some(client.clone());
        Ok(client)
    }

    /// SSH接続では、要求のたびに接続先でプロセスが起動する。
    fn is_ssh(&self) -> bool {
        let is_ssh = |host: &str| host.starts_with("ssh://");
        is_ssh(&self.spec)
            || self.spec == "local" && std::env::var("DOCKER_HOST").is_ok_and(|h| is_ssh(&h))
    }

    fn disconnect(&self) {
        *self.client.write().unwrap() = None;
    }
}

pub struct DockerHub {
    hosts: Vec<Arc<DockerHost>>,
    events: Sender<Event>,
    log_task: Option<JoinHandle<()>>,
}

impl DockerHub {
    pub fn spawn(specs: &[String], events: Sender<Event>) -> Self {
        let hosts: Vec<_> = specs
            .iter()
            .map(|spec| {
                Arc::new(DockerHost {
                    spec: spec.clone(),
                    client: RwLock::new(None),
                    ps_format: AtomicUsize::new(0),
                    cpu_times: Mutex::default(),
                })
            })
            .collect();
        for (index, host) in hosts.iter().enumerate() {
            tokio::spawn(monitor(index, host.clone(), events.clone()));
        }
        Self {
            hosts,
            events,
            log_task: None,
        }
    }

    pub fn act(&self, key: ContainerKey, name: String, action: ContainerAction) {
        let host = self.hosts[key.host].clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let event = match perform(&host, &key.id, action).await {
                Ok(()) => Event::info(format!("{} {name}: done", action.verb())),
                Err(error) => Event::error(format!("{} {name}: {error}", action.verb())),
            };
            let _ = events.send(event).await;
        });
    }

    pub fn fetch_top(&self, key: ContainerKey) {
        let host = self.hosts[key.host].clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let result = top(&host, &key.id).await.map_err(|e| e.to_string());
            let _ = events.send(Event::Top { key, result }).await;
        });
    }

    pub fn open_logs(&mut self, key: ContainerKey, session: u64) {
        self.close_logs();
        let host = self.hosts[key.host].clone();
        let events = self.events.clone();
        self.log_task = Some(tokio::spawn(async move {
            let reason = match follow_logs(&host, &key.id, session, &events).await {
                Ok(()) => "end of log".to_string(),
                Err(error) => error.to_string(),
            };
            let _ = events.send(Event::LogsEnded { session, reason }).await;
        }));
    }

    pub fn close_logs(&mut self) {
        if let Some(task) = self.log_task.take() {
            task.abort();
        }
    }
}

async fn monitor(index: usize, host: Arc<DockerHost>, events: Sender<Event>) {
    let mut streams: HashMap<String, JoinHandle<()>> = HashMap::new();
    let mut changes = None;
    loop {
        match list(&host).await {
            Ok((client, containers)) => {
                streams.retain(|id, task| {
                    let running = containers
                        .iter()
                        .any(|c| &c.id == id && c.state == "running");
                    if !running {
                        task.abort();
                    }
                    running && !task.is_finished()
                });
                for container in containers.iter().filter(|c| c.state == "running") {
                    streams.entry(container.id.clone()).or_insert_with(|| {
                        let key = ContainerKey {
                            host: index,
                            id: container.id.clone(),
                        };
                        let samples = if host.is_ssh() {
                            stream_samples(&client, &key.id)
                        } else {
                            poll_samples(client.clone(), key.id.clone())
                        };
                        tokio::spawn(watch_stats(client.clone(), samples, key, events.clone()))
                    });
                }
                let event = Event::Containers {
                    host: index,
                    containers,
                };
                if events.send(event).await.is_err() {
                    return;
                }
                let stream = changes.get_or_insert_with(|| container_changes(&client));
                if wait_for_change(stream).await.is_break() {
                    changes = None;
                    sleep(RETRY_INTERVAL).await;
                }
            }
            Err(error) => {
                host.disconnect();
                changes = None;
                streams.drain().for_each(|(_, task)| task.abort());
                let event = Event::HostDown {
                    host: index,
                    error: format!("{error:#}"),
                };
                if events.send(event).await.is_err() {
                    return;
                }
                sleep(RETRY_INTERVAL).await;
            }
        }
    }
}

/// 一覧の表示に影響する変更だけを流す。`exec`や`top`は、監視自体やヘルスチェックでも発生する。
fn container_changes(client: &Docker) -> BoxStream<'static, ()> {
    let filters = HashMap::from([("type", vec!["container"])]);
    let options = EventsOptionsBuilder::new().filters(&filters).build();
    client
        .events(Some(options))
        .take_while(|event| std::future::ready(event.is_ok()))
        .filter_map(|event| std::future::ready(event.ok().filter(changes_list).map(|_| ())))
        .boxed()
}

fn changes_list(event: &EventMessage) -> bool {
    let action = event.action.as_deref().unwrap_or_default();
    matches!(
        action,
        "create" | "start" | "die" | "destroy" | "pause" | "unpause" | "rename"
    ) || action.starts_with("health_status")
}

/// 一覧を取り直す時期まで待つ。通知が途切れたときは`Break`を返す。
async fn wait_for_change(changes: &mut (impl Stream<Item = ()> + Unpin)) -> ControlFlow<()> {
    match timeout(LIST_INTERVAL, changes.next()).await {
        Err(_) => return ControlFlow::Continue(()),
        Ok(None) => return ControlFlow::Break(()),
        Ok(Some(())) => {}
    }
    sleep(CHANGE_DELAY).await;
    while let Some(change) = changes.next().now_or_never() {
        if change.is_none() {
            return ControlFlow::Break(());
        }
    }
    ControlFlow::Continue(())
}

async fn list(host: &DockerHost) -> Result<(Docker, Vec<ContainerSummary>)> {
    let client = host.connect()?;
    let options = ListContainersOptionsBuilder::new().all(true).build();
    let containers = timeout(LIST_TIMEOUT, client.list_containers(Some(options)))
        .await
        .context("docker did not respond")??;
    let containers = containers.into_iter().filter_map(summarize).collect();
    Ok((client, containers))
}

fn summarize(container: ApiContainer) -> Option<ContainerSummary> {
    let id = container.id?;
    let name = container
        .names
        .and_then(|names| names.into_iter().next())
        .map(|name| name.trim_start_matches('/').to_string())
        .unwrap_or_else(|| id.chars().take(12).collect());
    Some(ContainerSummary {
        id,
        name,
        image: container.image.unwrap_or_default(),
        state: container.state.map(|s| s.to_string()).unwrap_or_default(),
        status: container.status.unwrap_or_default(),
        created: container.created.unwrap_or_default(),
    })
}

fn stream_samples(client: &Docker, id: &str) -> BoxStream<'static, ContainerStatsResponse> {
    let options = StatsOptionsBuilder::new().stream(true).build();
    client
        .stats(id, Some(options))
        .take_while(|response| std::future::ready(response.is_ok()))
        .filter_map(|response| std::future::ready(response.ok()))
        .boxed()
}

fn poll_samples(client: Docker, id: String) -> BoxStream<'static, ContainerStatsResponse> {
    let options = StatsOptionsBuilder::new()
        .stream(false)
        .one_shot(true)
        .build();
    futures_util::stream::unfold(0, move |count| {
        let (client, id, options) = (client.clone(), id.clone(), options.clone());
        async move {
            match count {
                0 => {}
                // 使用率は2回目の取得で決まるため、最初の表示を待たせない
                1 => sleep(Duration::from_secs(1)).await,
                _ => sleep(STATS_INTERVAL).await,
            }
            let response = client.stats(&id, Some(options)).next().await;
            Some((response.and_then(|r| r.ok()), count + 1))
        }
    })
    .filter_map(std::future::ready)
    .boxed()
}

/// コンテナに割り当てられたコア数。上限がなければ`None`を返す。
fn cpu_limit(config: &HostConfig) -> Option<f64> {
    let positive = |value: Option<i64>| value.filter(|v| *v > 0).map(|v| v as f64);
    let nano = positive(config.nano_cpus).map(|v| v / 1e9);
    let quota = positive(config.cpu_quota)
        .map(|quota| quota / positive(config.cpu_period).unwrap_or(100_000.0));
    let cpuset = config.cpuset_cpus.as_deref().and_then(count_cpuset);
    [nano, quota, cpuset.map(f64::from)]
        .into_iter()
        .flatten()
        .reduce(f64::min)
}

/// 「0-2,5」のような指定に含まれるコアの数。
fn count_cpuset(cpuset: &str) -> Option<u32> {
    cpuset
        .split(',')
        .map(|range| {
            let (first, last) = range.split_once('-').unwrap_or((range, range));
            let [first, last] = [first, last].map(|v| v.trim().parse::<u32>().ok());
            Some(last?.checked_sub(first?)? + 1)
        })
        .sum()
}

async fn watch_stats(
    client: Docker,
    mut samples: BoxStream<'static, ContainerStatsResponse>,
    key: ContainerKey,
    events: Sender<Event>,
) {
    let container = client.inspect_container(&key.id, None).await.ok();
    let limit = container
        .and_then(|c| c.host_config)
        .and_then(|config| cpu_limit(&config));
    let mut previous: Option<(Instant, ContainerCpuStats, IoTotals)> = None;
    while let Some(response) = samples.next().await {
        let now = Instant::now();
        let totals = IoTotals::from(&response);
        let stats = previous.as_ref().and_then(|(at, cpu, io)| {
            compute_stats(&response, cpu, totals, ((now - *at).as_secs_f64(), *io))
        });
        previous = response.cpu_stats.map(|cpu| (now, cpu, totals));
        let Some(mut stats) = stats else {
            continue;
        };
        stats.cpu_limit = limit.map_or(stats.cpu_limit, |limit| limit.min(stats.cpu_limit));
        let key = key.clone();
        if events.send(Event::Stats { key, stats }).await.is_err() {
            return;
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct IoTotals {
    /// 受信と送信のバイト数
    net: Option<(u64, u64)>,
    read: u64,
    write: u64,
}

impl From<&ContainerStatsResponse> for IoTotals {
    fn from(response: &ContainerStatsResponse) -> Self {
        let mut totals = Self::default();
        for network in response.networks.iter().flat_map(HashMap::values) {
            let (rx, tx) = totals.net.get_or_insert_default();
            *rx += network.rx_bytes.unwrap_or(0);
            *tx += network.tx_bytes.unwrap_or(0);
        }
        let entries = response
            .blkio_stats
            .iter()
            .flat_map(|b| b.io_service_bytes_recursive.iter().flatten());
        for entry in entries {
            let value = entry.value.unwrap_or(0);
            match entry.op.as_deref() {
                Some(op) if op.eq_ignore_ascii_case("read") => totals.read += value,
                Some(op) if op.eq_ignore_ascii_case("write") => totals.write += value,
                _ => {}
            }
        }
        totals
    }
}

fn compute_stats(
    response: &ContainerStatsResponse,
    precpu: &ContainerCpuStats,
    totals: IoTotals,
    (secs, previous): (f64, IoTotals),
) -> Option<ContainerStats> {
    let cpu = response.cpu_stats.as_ref()?;
    let usage = |stats: &ContainerCpuStats| stats.cpu_usage.as_ref().and_then(|u| u.total_usage);
    let system_delta = cpu
        .system_cpu_usage?
        .checked_sub(precpu.system_cpu_usage.filter(|v| *v > 0)?)
        .filter(|delta| *delta > 0)?;
    let cpu_delta = usage(cpu)?.saturating_sub(usage(precpu)?);
    let online_cpus = cpu.online_cpus.unwrap_or(1).max(1);

    let memory = response.memory_stats.as_ref();
    let cache = memory
        .and_then(|m| m.stats.as_ref())
        .and_then(|s| {
            s.get("inactive_file")
                .or_else(|| s.get("total_inactive_file"))
        })
        .copied()
        .unwrap_or(0);
    let mem = memory
        .and_then(|m| m.usage)
        .unwrap_or(0)
        .saturating_sub(cache);

    let rate =
        |total: u64, previous: u64| total.saturating_sub(previous) as f64 / secs.max(f64::EPSILON);
    let net = totals.net.zip(previous.net);
    Some(ContainerStats {
        cpu: cpu_delta as f64 / system_delta as f64 * online_cpus as f64 * 100.0,
        online_cpus,
        cpu_limit: online_cpus as f64,
        mem,
        mem_limit: memory.and_then(|m| m.limit).unwrap_or(0),
        net_rx: net.map(|(total, previous)| rate(total.0, previous.0)),
        net_tx: net.map(|(total, previous)| rate(total.1, previous.1)),
        disk_read: rate(totals.read, previous.read),
        disk_write: rate(totals.write, previous.write),
    })
}

async fn perform(host: &DockerHost, id: &str, action: ContainerAction) -> Result<()> {
    let client = host.client()?;
    match action {
        ContainerAction::Start => {
            client.start_container(id, None).await?;
        }
        ContainerAction::Stop => {
            client.stop_container(id, None).await?;
        }
        ContainerAction::Restart => client.restart_container(id, None).await?,
        ContainerAction::Remove => {
            let options = RemoveContainerOptionsBuilder::new().force(true).build();
            client.remove_container(id, Some(options)).await?;
        }
    }
    Ok(())
}

/// 使える`ps`の書式はDockerホストのOSで違う（Rancher DesktopのVMはBusyBox）ため、詳しい順に試す。
const PS_FORMATS: [Option<&str>; 4] = [
    Some("-eo pid,ppid,pcpu,pmem,rss,stat,etime,args --sort=-pcpu"),
    Some("-o pid,ppid,rss,stat,etime,time,args"),
    Some("-o pid,ppid,rss,args"),
    None,
];

async fn top(host: &DockerHost, id: &str) -> Result<TopTable> {
    let client = host.client()?;
    let mut format = host.ps_format.load(Ordering::Relaxed);
    loop {
        let options = PS_FORMATS[format].map(|args| TopOptionsBuilder::new().ps_args(args).build());
        match client.top_processes(id, options).await {
            Ok(response) => {
                host.ps_format.store(format, Ordering::Relaxed);
                let mut titles = response.titles.unwrap_or_default();
                let mut rows = response.processes.unwrap_or_default();
                let now = Instant::now();
                let mut cpu_times = host.cpu_times.lock().unwrap();
                cpu_times.retain(|_, times| times.is_fresh(now));
                let times = cpu_times.entry(id.to_string()).or_default();
                add_cpu_usage(&mut titles, &mut rows, times, now);
                return Ok(normalize_top(titles, rows));
            }
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 500, ..
            }) if format + 1 < PS_FORMATS.len() => format += 1,
            Err(error) => return Err(error.into()),
        }
    }
}

/// BusyBoxの`ps`には使用率がなく、累計時間も秒単位なので、この長さの差分から計算する。
const CPU_WINDOW: Duration = Duration::from_secs(10);
const CPU_TIMES_TTL: Duration = Duration::from_secs(60);

/// 1つのコンテナの、プロセスごとの累計CPU時間の履歴。
#[derive(Default)]
struct CpuTimes(VecDeque<(Instant, HashMap<String, u64>)>);

impl CpuTimes {
    fn is_fresh(&self, now: Instant) -> bool {
        self.0
            .back()
            .is_some_and(|(at, _)| now.duration_since(*at) < CPU_TIMES_TTL)
    }

    /// 今回の値を加え、差分をとる相手（`CPU_WINDOW`以上前で最も新しい値）を先頭に残す。
    fn push(&mut self, now: Instant, times: HashMap<String, u64>) {
        self.0.push_back((now, times));
        while self
            .0
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= CPU_WINDOW)
        {
            self.0.pop_front();
        }
    }

    fn recent_usage(&self, now: Instant, pid: &str, time: u64) -> Option<f64> {
        let (at, times) = self.0.front()?;
        let elapsed = now.duration_since(*at);
        let used = time.checked_sub(*times.get(pid)?)?;
        (elapsed >= CPU_WINDOW).then_some(used as f64 / elapsed.as_secs_f64() * 100.0)
    }
}

/// 使用率の列がない結果に、累計時間から求めた列を加える。
/// 直近の値を求められないプロセスは、起動してからの平均に`~`を付けて示す。
fn add_cpu_usage(
    titles: &mut [String],
    rows: &mut [Vec<String>],
    history: &mut CpuTimes,
    now: Instant,
) {
    let column = |title: &str| titles.iter().position(|t| t == title);
    let (Some(pid), Some(time), None) = (column("PID"), column("TIME"), column("%CPU")) else {
        return;
    };
    let elapsed = column("ELAPSED");
    let cell = |row: &[String], column: usize| row.get(column).and_then(|c| parse_elapsed(c));
    let times = rows
        .iter()
        .filter_map(|row| match cell(row, time)? {
            (time, 1) => Some((row[pid].clone(), time)),
            _ => None,
        })
        .collect();
    history.push(now, times);

    let usage = |row: &[String]| {
        let (time, precision) = cell(row, time)?;
        let recent = history.recent_usage(now, &row[pid], time);
        if let Some(usage) = recent.filter(|_| precision == 1) {
            return Some((usage, ""));
        }
        let (age, _) = cell(row, elapsed?)?;
        let mark = if age > CPU_WINDOW.as_secs() { "~" } else { "" };
        Some((time as f64 / age.max(1) as f64 * 100.0, mark))
    };
    let usages: HashMap<_, _> = rows
        .iter()
        .filter_map(|row| Some((row[pid].clone(), usage(row)?)))
        .collect();
    let value = |row: &[String]| usages.get(&row[pid]).map_or(-1.0, |(usage, _)| *usage);
    rows.sort_by(|a, b| value(b).total_cmp(&value(a)));
    for row in rows.iter_mut() {
        let text = usages
            .get(&row[pid])
            .map_or("-".into(), |(usage, mark)| format!("{mark}{usage:.0}"));
        if let Some(cell) = row.get_mut(time) {
            *cell = text;
        }
    }
    titles[time] = "%CPU".into();
}

fn normalize_top(mut titles: Vec<String>, mut rows: Vec<Vec<String>>) -> TopTable {
    type Convert = fn(&str) -> Option<String>;
    let columns: [(&str, &str, Convert); 3] = [
        // BusyBoxのpsは大きな値を「12m」のように単位付きで返すので、そのまま残す
        ("RSS", "MEM", |cell| {
            Some(crate::format::bytes(cell.parse::<u64>().ok()? * 1024))
        }),
        ("STAT", "STATE", |cell| {
            let label = match cell.chars().next()? {
                'R' => "run",
                'S' => "sleep",
                'I' => "idle",
                'D' => "disk",
                'T' | 't' => "stop",
                'Z' => "zombie",
                'X' => "dead",
                _ => return None,
            };
            Some(label.into())
        }),
        ("ELAPSED", "UPTIME", |cell| {
            parse_elapsed(cell).map(|(secs, _)| crate::format::duration(secs))
        }),
    ];
    for (from, to, convert) in columns {
        let Some(column) = titles.iter().position(|title| title == from) else {
            continue;
        };
        titles[column] = to.into();
        for cell in rows.iter_mut().filter_map(|row| row.get_mut(column)) {
            if let Some(text) = convert(cell) {
                *cell = text;
            }
        }
    }
    TopTable { titles, rows }
}

/// `ps`の`[[日-]時:]分:秒`を秒に直し、値の刻み（秒）とともに返す。
/// BusyBoxは、1時間以上を`3h20`、1日以上を`2d03`と略す。
fn parse_elapsed(text: &str) -> Option<(u64, u64)> {
    let number = |text: &str| text.trim().parse::<u64>().ok();
    for (unit, major, minor) in [('h', 3600, 60), ('d', 86400, 3600)] {
        if let Some((left, right)) = text.split_once(unit) {
            return Some((number(left)? * major + number(right)? * minor, minor));
        }
    }
    let (days, clock) = text.split_once('-').unwrap_or(("0", text));
    let seconds = clock
        .split(':')
        .try_fold(0, |total, part| Some(total * 60 + number(part)?))?;
    Some((number(days)? * 86400 + seconds, 1))
}

async fn follow_logs(
    host: &DockerHost,
    id: &str,
    session: u64,
    events: &Sender<Event>,
) -> Result<()> {
    let options = LogsOptionsBuilder::new()
        .follow(true)
        .stdout(true)
        .stderr(true)
        .tail(LOG_TAIL)
        .build();
    let client = host.client()?;
    let mut chunks = std::pin::pin!(client.logs(id, Some(options)).ready_chunks(LOG_BATCH));
    let mut stdout = LineBuffer::default();
    let mut stderr = LineBuffer::default();
    while let Some(batch) = chunks.next().await {
        let mut lines = Vec::new();
        let mut failure = None;
        for output in batch {
            match output {
                Ok(LogOutput::StdErr { message }) => stderr.push(&message, true, &mut lines),
                Ok(output) => stdout.push(&output.into_bytes(), false, &mut lines),
                Err(error) => failure = Some(error),
            }
        }
        events.send(Event::Logs { session, lines }).await?;
        if let Some(error) = failure {
            return Err(error.into());
        }
    }
    let mut lines = Vec::new();
    stdout.flush(false, &mut lines);
    stderr.flush(true, &mut lines);
    events.send(Event::Logs { session, lines }).await?;
    Ok(())
}

/// TTY付きコンテナのログは行の途中で分割されて届くため、改行まで溜める。
#[derive(Default)]
struct LineBuffer(Vec<u8>);

impl LineBuffer {
    fn push(&mut self, chunk: &[u8], is_stderr: bool, lines: &mut Vec<LogLine>) {
        self.0.extend_from_slice(chunk);
        while let Some(end) = self.0.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.0.drain(..=end).collect();
            lines.push(to_log_line(&line, is_stderr));
        }
    }

    fn flush(&mut self, is_stderr: bool, lines: &mut Vec<LogLine>) {
        if !self.0.is_empty() {
            lines.push(to_log_line(&std::mem::take(&mut self.0), is_stderr));
        }
    }
}

fn to_log_line(bytes: &[u8], is_stderr: bool) -> LogLine {
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_end_matches(['\r', '\n']);
    let text = text.rsplit('\r').next().unwrap_or_default();
    LogLine {
        text: text.replace('\t', "    "),
        is_stderr,
    }
}

#[cfg(test)]
mod tests {
    use bollard::models::{
        ContainerBlkioStatEntry, ContainerBlkioStats, ContainerCpuStats, ContainerCpuUsage,
        ContainerMemoryStats, ContainerNetworkStats,
    };

    use super::*;

    fn cpu(total: u64, system: Option<u64>) -> Option<ContainerCpuStats> {
        Some(ContainerCpuStats {
            cpu_usage: Some(ContainerCpuUsage {
                total_usage: Some(total),
                ..Default::default()
            }),
            system_cpu_usage: system,
            online_cpus: Some(4),
            ..Default::default()
        })
    }

    fn response() -> ContainerStatsResponse {
        ContainerStatsResponse {
            cpu_stats: cpu(300, Some(2_000)),
            memory_stats: Some(ContainerMemoryStats {
                usage: Some(1_000),
                limit: Some(4_000),
                stats: Some(HashMap::from([("inactive_file".into(), 400)])),
                ..Default::default()
            }),
            networks: Some(HashMap::from([(
                "eth0".into(),
                ContainerNetworkStats {
                    rx_bytes: Some(500),
                    ..Default::default()
                },
            )])),
            ..Default::default()
        }
    }

    #[test]
    fn stats_match_docker_cli_formula() {
        let response = response();
        let totals = IoTotals::from(&response);
        let previous = IoTotals {
            net: Some((100, 0)),
            ..Default::default()
        };
        let stats = compute_stats(
            &response,
            &cpu(100, Some(1_000)).unwrap(),
            totals,
            (2.0, previous),
        )
        .unwrap();
        assert!((stats.cpu - 80.0).abs() < 1e-9);
        assert_eq!(stats.mem, 600);
        assert_eq!(stats.net_rx, Some(200.0));
    }

    #[test]
    fn missing_networks_are_not_reported_as_zero_traffic() {
        let precpu = cpu(100, Some(1_000)).unwrap();
        let io = IoTotals::default();
        for networks in [None, Some(HashMap::new())] {
            let mut response = response();
            response.networks = networks;
            let totals = IoTotals::from(&response);
            let stats = compute_stats(&response, &precpu, totals, (3.0, io)).unwrap();
            assert_eq!(stats.net(), None);
        }
        // 途中でネットワークにつないだとき、それまでの累計を速度として扱わない
        let response = response();
        let totals = IoTotals::from(&response);
        let stats = compute_stats(&response, &precpu, totals, (3.0, io)).unwrap();
        assert_eq!(stats.net(), None);
    }

    #[test]
    fn disk_totals_accept_both_cgroup_versions() {
        let entry = |op: &str, value| ContainerBlkioStatEntry {
            op: Some(op.into()),
            value: Some(value),
            ..Default::default()
        };
        let response = ContainerStatsResponse {
            blkio_stats: Some(ContainerBlkioStats {
                io_service_bytes_recursive: Some(vec![
                    entry("Read", 1),
                    entry("read", 2),
                    entry("Write", 10),
                    entry("write", 20),
                    entry("Total", 100),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        };
        let totals = IoTotals::from(&response);
        assert_eq!((totals.read, totals.write), (3, 30));
    }

    #[test]
    fn cpu_limit_is_the_smallest_of_the_settings() {
        let config = |nano_cpus, cpu_quota, cpuset: &str| HostConfig {
            nano_cpus: Some(nano_cpus),
            cpu_quota: Some(cpu_quota),
            cpu_period: Some(0),
            cpuset_cpus: Some(cpuset.into()),
            ..Default::default()
        };
        assert_eq!(cpu_limit(&config(0, 0, "")), None);
        assert_eq!(cpu_limit(&config(1_500_000_000, 0, "")), Some(1.5));
        assert_eq!(cpu_limit(&config(0, 50_000, "")), Some(0.5));
        assert_eq!(cpu_limit(&config(0, 0, "0-2,5")), Some(4.0));
        assert_eq!(cpu_limit(&config(3_000_000_000, 0, "0,1")), Some(2.0));
    }

    #[test]
    fn top_memory_is_shown_in_readable_units() {
        let titles = vec!["PID".into(), "RSS".into(), "COMMAND".into()];
        let row = |rss: &str| vec!["1".into(), rss.into(), "sh".into()];
        let table = normalize_top(titles, vec![row("2048"), row("12m")]);
        assert_eq!(table.titles[1], "MEM");
        assert_eq!(table.rows[0][1], "2.0M");
        assert_eq!(table.rows[1][1], "12m");
    }

    #[test]
    fn top_state_and_uptime_match_the_host_columns() {
        let titles = ["STAT", "ELAPSED"].map(String::from).into();
        let row = |state: &str, elapsed: &str| vec![state.into(), elapsed.into()];
        let rows = vec![
            row("Ss+", "01:05"),
            row("D", "2-03:04:05"),
            row("?", "3h20"),
            row("?", "unknown"),
        ];
        let table = normalize_top(titles, rows);
        assert_eq!(table.titles, ["STATE", "UPTIME"]);
        assert_eq!(table.rows[0], ["sleep", "1m 5s"]);
        assert_eq!(table.rows[1], ["disk", "2d 3h"]);
        assert_eq!(table.rows[2], ["?", "3h 20m"]);
        assert_eq!(table.rows[3], ["?", "unknown"]);
    }

    #[test]
    fn cpu_usage_is_derived_from_the_cumulative_time() {
        let start = Instant::now();
        let mut history = CpuTimes::default();
        let mut usage = |secs, rows: &[[&str; 3]]| {
            let mut titles = ["PID", "ELAPSED", "TIME"].map(String::from);
            let mut rows: Vec<_> = rows.iter().map(|r| r.map(String::from).to_vec()).collect();
            let now = start + Duration::from_secs(secs);
            add_cpu_usage(&mut titles, &mut rows, &mut history, now);
            assert_eq!(titles[2], "%CPU");
            let rows = rows.iter().map(|row| format!("{} {}", row[0], row[2]));
            rows.collect::<Vec<_>>()
        };
        let first = usage(0, &[["1", "50:00", "0:30"], ["2", "10h00", "1h00"]]);
        assert_eq!(first, ["2 ~10", "1 ~1"]);
        usage(4, &[["1", "50:04", "0:31"]]);
        let recent = usage(
            10,
            &[
                ["1", "50:10", "0:35"],
                ["2", "10h00", "1h00"],
                ["3", "0:02", "0:02"],
                ["4", "0:02", "?"],
            ],
        );
        assert_eq!(recent, ["3 100", "1 50", "2 ~10", "4 -"]);
        // 4秒の値が比較の相手になる
        assert_eq!(usage(14, &[["1", "50:14", "0:36"]]), ["1 50"]);
    }

    #[test]
    fn cpu_usage_reported_by_ps_is_kept() {
        let mut titles = ["PID", "%CPU", "TIME"].map(String::from);
        let mut rows = vec![["1", "2.5", "0:30"].map(String::from).to_vec()];
        let now = Instant::now();
        add_cpu_usage(&mut titles, &mut rows, &mut CpuTimes::default(), now);
        assert_eq!(rows[0], ["1", "2.5", "0:30"]);
    }

    #[test]
    fn stopped_container_has_no_stats() {
        let mut response = response();
        response.cpu_stats = cpu(0, None);
        let precpu = cpu(100, Some(1_000)).unwrap();
        let io = IoTotals::default();
        assert_eq!(compute_stats(&response, &precpu, io, (3.0, io)), None);
    }

    #[test]
    fn only_events_that_change_the_list_are_followed() {
        let is_followed = |action: &str| {
            changes_list(&EventMessage {
                action: Some(action.into()),
                ..Default::default()
            })
        };
        assert!(is_followed("start"));
        assert!(is_followed("health_status: unhealthy"));
        assert!(!is_followed("top"));
        assert!(!is_followed("exec_start: sh"));
    }

    #[test]
    fn log_lines_are_joined_across_chunks() {
        let mut buffer = LineBuffer::default();
        let mut lines = Vec::new();
        buffer.push(b"hel", false, &mut lines);
        assert!(lines.is_empty());
        buffer.push(b"lo\r\n10%\r20%\nrest", false, &mut lines);
        buffer.flush(false, &mut lines);
        let texts: Vec<_> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["hello", "20%", "rest"]);
    }
}
