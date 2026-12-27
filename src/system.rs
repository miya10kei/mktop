use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::mpsc::{Receiver, RecvTimeoutError},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use sysinfo::{
    Components, Disks, Networks, Pid, Process, ProcessRefreshKind, ProcessStatus,
    ProcessesToUpdate, Signal, System, UpdateKind, Users,
};
use tokio::sync::mpsc::Sender;

use crate::{command, event::Event};

#[derive(Clone, Debug, Default)]
pub struct SystemSnapshot {
    pub hostname: String,
    pub uptime: u64,
    pub load: [f64; 3],
    pub cpu: f64,
    pub cores: Vec<f64>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub net_rx: f64,
    pub net_tx: f64,
    pub disk_read: f64,
    pub disk_write: f64,
    pub disks: Vec<DiskInfo>,
    pub temps: Vec<(String, f32)>,
    pub processes: Vec<ProcessInfo>,
}

#[derive(Clone, Debug)]
pub struct DiskInfo {
    pub mount: String,
    pub used: u64,
    pub total: u64,
    pub read: f64,
    pub write: f64,
}

#[derive(Clone, Debug, Default)]
pub struct ProcessInfo {
    pub pid: u32,
    pub parent: u32,
    pub start_time: u64,
    pub name: String,
    pub command: String,
    /// 一覧に出す、何が動いているかを表す短い表記。
    pub summary: String,
    pub user: String,
    pub cpu: f64,
    pub mem: u64,
    pub read: f64,
    pub write: f64,
    pub state: &'static str,
    /// 起動してからの秒数。
    pub uptime: u64,
    pub container_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KillSignal {
    Term,
    Kill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KillRequest {
    pub pid: u32,
    pub start_time: u64,
    pub name: String,
    pub signal: KillSignal,
}

struct Collector {
    system: System,
    networks: Networks,
    disks: Disks,
    components: Option<Components>,
    users: Users,
    container_ids: HashMap<(u32, u64), String>,
    own_container: Option<String>,
    last_refresh: Instant,
}

impl Collector {
    fn new() -> Result<Self> {
        let mut collector = Self {
            system: System::new()?,
            networks: Networks::new_with_refreshed_list()?,
            disks: Disks::new_with_refreshed_list()?,
            components: Components::new_with_refreshed_list().ok(),
            users: Users::new_with_refreshed_list()?,
            container_ids: HashMap::new(),
            own_container: own_container_id(),
            last_refresh: Instant::now(),
        };
        collector.refresh();
        Ok(collector)
    }

    fn refresh(&mut self) -> Duration {
        self.system.refresh_memory();
        self.system.refresh_cpu_usage();
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .without_tasks()
                .with_cpu()
                .with_memory()
                .with_disk_usage()
                .with_user(UpdateKind::OnlyIfNotSet)
                .with_cmd(UpdateKind::Always),
        );
        self.networks.refresh(true);
        self.disks.refresh(true);
        if let Some(components) = &mut self.components {
            components.refresh(true);
        }
        let elapsed = self.last_refresh.elapsed();
        self.last_refresh = Instant::now();
        elapsed
    }

    fn snapshot(&mut self) -> SystemSnapshot {
        let secs = self.refresh().as_secs_f64().max(0.001);
        let per_sec = |bytes: u64| bytes as f64 / secs;

        let (rx, tx) = self
            .networks
            .iter()
            .filter(|(name, _)| !is_virtual_interface(&name.to_string_lossy()))
            .fold((0, 0), |(rx, tx), (_, data)| {
                (rx + data.received(), tx + data.transmitted())
            });

        let mut seen_devices = HashSet::new();
        let (mut read, mut written) = (0, 0);
        let mut disks = Vec::new();
        for disk in self.disks.iter() {
            // 起動中のコンテナの数だけ並ぶため除く。コンテナ内で動かすと / 自体がoverlayになる
            let is_container_root =
                disk.file_system() == "overlay" && disk.mount_point() != Path::new("/");
            if is_container_root
                || disk.total_space() == 0
                || !seen_devices.insert(disk.name().to_os_string())
            {
                continue;
            }
            let usage = disk.usage();
            read += usage.read_bytes;
            written += usage.written_bytes;
            disks.push(DiskInfo {
                mount: disk.mount_point().display().to_string(),
                used: disk.total_space().saturating_sub(disk.available_space()),
                total: disk.total_space(),
                read: per_sec(usage.read_bytes),
                write: per_sec(usage.written_bytes),
            });
        }

        let mut temps: Vec<_> = self
            .components
            .iter()
            .flat_map(|components| components.iter())
            .filter_map(|c| Some((c.label().to_string(), c.temperature()?)))
            .collect();
        temps.sort_by(|a, b| b.1.total_cmp(&a.1));

        let load = System::load_average()
            .map(|l| [l.one, l.five, l.fifteen])
            .unwrap_or_default();

        SystemSnapshot {
            hostname: System::host_name().unwrap_or_default(),
            uptime: System::uptime().unwrap_or_default(),
            load,
            cpu: self.system.global_cpu_usage() as f64,
            cores: self
                .system
                .cpus()
                .iter()
                .map(|c| c.usage() as f64)
                .collect(),
            mem_used: self.system.used_memory(),
            mem_total: self.system.total_memory(),
            swap_used: self.system.used_swap(),
            swap_total: self.system.total_swap(),
            net_rx: per_sec(rx),
            net_tx: per_sec(tx),
            disk_read: per_sec(read),
            disk_write: per_sec(written),
            disks,
            temps,
            processes: self.processes(secs),
        }
    }

    fn processes(&mut self, secs: f64) -> Vec<ProcessInfo> {
        let mut previous = std::mem::take(&mut self.container_ids);
        let mut container_ids = HashMap::new();
        let processes = self
            .system
            .processes()
            .values()
            .map(|process| {
                let key = (process.pid().as_u32(), process.start_time());
                // コンテナのPID 1はcgroup参加前に見えることがあるため、未検出の結果は保持せず毎回読み直す
                let container_id = previous.remove(&key).or_else(|| {
                    let cgroup = read_cgroup(key.0)?;
                    parse_container_id(&cgroup).or_else(|| {
                        self.own_container
                            .clone()
                            .filter(|_| is_own_cgroup(&cgroup))
                    })
                });
                if let Some(id) = &container_id {
                    container_ids.insert(key, id.clone());
                }
                self.describe(process, secs, container_id)
            })
            .collect();
        self.container_ids = container_ids;
        processes
    }

    fn describe(&self, process: &Process, secs: f64, container_id: Option<String>) -> ProcessInfo {
        let name = process.name().to_string_lossy().into_owned();
        let mut args: Vec<_> = process
            .cmd()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        if args.is_empty() {
            args.push(format!("[{name}]"));
        }
        let user = process
            .user_id()
            .map(|uid| match self.users.get_user_by_id(uid) {
                Some(user) => user.name().to_string(),
                None => uid.to_string(),
            })
            .unwrap_or_default();
        let io = process.disk_usage();
        ProcessInfo {
            pid: process.pid().as_u32(),
            parent: process.parent().map_or(0, Pid::as_u32),
            start_time: process.start_time(),
            summary: command::summarize(&args),
            command: args.join(" "),
            name,
            user,
            cpu: process.cpu_usage() as f64,
            mem: process.memory(),
            read: io.read_bytes as f64 / secs,
            write: io.written_bytes as f64 / secs,
            state: state_label(process.status()),
            uptime: process.run_time(),
            container_id,
        }
    }
}

fn state_label(status: ProcessStatus) -> &'static str {
    match status {
        ProcessStatus::Run => "run",
        ProcessStatus::Sleep => "sleep",
        ProcessStatus::Idle => "idle",
        ProcessStatus::UninterruptibleDiskSleep => "disk",
        ProcessStatus::Stop | ProcessStatus::Tracing => "stop",
        ProcessStatus::Zombie => "zombie",
        ProcessStatus::Dead => "dead",
        _ => "-",
    }
}

pub fn run(interval: Duration, requests: Receiver<KillRequest>, events: Sender<Event>) {
    let mut collector = match Collector::new() {
        Ok(collector) => collector,
        Err(error) => {
            let _ = events.blocking_send(Event::error(format!("system metrics: {error}")));
            return;
        }
    };
    let mut next = Instant::now() + sysinfo::MINIMUM_CPU_UPDATE_INTERVAL;
    loop {
        match requests.recv_timeout(next.saturating_duration_since(Instant::now())) {
            Ok(request) => {
                let event = match kill(&request) {
                    Ok(()) => Event::info(format!(
                        "sent {:?} to {} ({})",
                        request.signal, request.name, request.pid
                    )),
                    Err(error) => Event::error(format!("kill {}: {error}", request.pid)),
                };
                if events.blocking_send(event).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let snapshot = Box::new(collector.snapshot());
                if events.blocking_send(Event::System(snapshot)).is_err() {
                    return;
                }
                next = Instant::now() + interval;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn kill(request: &KillRequest) -> Result<()> {
    let pid = Pid::from_u32(request.pid);
    let mut system = System::new()?;
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    // 確認ダイアログの表示中にPIDが再利用されると、無関係なプロセスを止めてしまう
    let process = system
        .process(pid)
        .filter(|p| p.start_time() == request.start_time)
        .ok_or_else(|| anyhow!("process already exited"))?;
    let signal = match request.signal {
        KillSignal::Term => Signal::Term,
        KillSignal::Kill => Signal::Kill,
    };
    match process.kill_with(signal) {
        Some(true) => Ok(()),
        Some(false) => Err(anyhow!("operation not permitted")),
        None => Err(anyhow!("signal not supported on this platform")),
    }
}

/// 物理NICを通る通信が、ブリッジやトンネルのIFでも計上されて二重になるのを防ぐ。
fn is_virtual_interface(name: &str) -> bool {
    const PREFIXES: [&str; 11] = [
        "lo",
        "veth",
        "docker",
        "br-",
        "bridge",
        "virbr",
        "cni",
        "tun",
        "utun",
        "wg",
        "tailscale",
    ];
    PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// Linux以外では`/proc`がなく、常に`None`になる。
fn read_cgroup(pid: u32) -> Option<String> {
    std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
}

/// cgroupの名前空間が分かれたコンテナの中では、自分のcgroupにコンテナIDが現れない。
/// ホスト名は`--net=host`などで変わるため、Dockerが`/etc`にマウントするファイルの出所から調べる。
fn own_container_id() -> Option<String> {
    if parse_container_id(&read_cgroup(std::process::id())?).is_some() {
        return None;
    }
    parse_own_container_id(&std::fs::read_to_string("/proc/self/mountinfo").ok()?)
}

fn parse_own_container_id(mountinfo: &str) -> Option<String> {
    mountinfo.lines().find_map(|line| {
        let mut fields = line.split(' ').skip(3);
        let (root, target) = (fields.next()?, fields.next()?);
        ["/etc/hostname", "/etc/hosts", "/etc/resolv.conf"]
            .contains(&target)
            .then(|| parse_container_id(root))?
    })
}

/// 名前空間の外にあるcgroupは、`/..`で始まるパスになる。
fn is_own_cgroup(cgroup: &str) -> bool {
    !cgroup.contains(":/..")
}

fn parse_container_id(cgroup: &str) -> Option<String> {
    cgroup
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find(|part| part.len() == 64 && part.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_id_is_found_in_every_cgroup_layout() {
        let id = "0123456789abcdef".repeat(4);
        for cgroup in [
            format!("0::/system.slice/docker-{id}.scope\n"),
            format!("0::/docker/{id}\n"),
            format!("12:cpu,cpuacct:/docker/{id}\n0::/\n"),
            format!("0::/docker/{id}/init.scope\n"),
        ] {
            assert_eq!(parse_container_id(&cgroup).as_deref(), Some(id.as_str()));
        }
    }

    #[test]
    fn host_process_has_no_container_id() {
        assert_eq!(parse_container_id("0::/user.slice/user-1000.slice\n"), None);
        assert_eq!(parse_container_id("0::/\n"), None);
    }

    #[test]
    fn own_container_is_found_from_the_files_docker_mounts() {
        let id = "0123456789abcdef".repeat(4);
        let other = "f".repeat(64);
        let mountinfo = format!(
            "10 1 0:48 / / rw - overlay overlay rw\n\
             11 1 254:0 /var/lib/docker/containers/{other}/mounts/shm /dev/shm rw - ext4 /dev/vda rw\n\
             12 1 254:0 /docker/containers/{id}/hostname /etc/hostname rw - ext4 /dev/vda rw\n"
        );
        assert_eq!(parse_own_container_id(&mountinfo), Some(id));
        assert!(is_own_cgroup("0::/\n"));
        assert!(!is_own_cgroup("0::/../../user.slice\n"));
    }

    #[test]
    fn kill_refuses_a_reused_pid() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let request = KillRequest {
            pid: child.id(),
            start_time: 1,
            name: "sleep".into(),
            signal: KillSignal::Term,
        };
        assert!(kill(&request).is_err());
        assert!(child.try_wait().unwrap().is_none());
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
