mod app;
mod command;
mod docker;
mod event;
mod format;
mod icon;
mod system;
mod table;
mod tree;
mod ui;

use std::{
    io::{IsTerminal, stdout},
    sync::mpsc as std_mpsc,
    time::Duration,
};

use anyhow::{Result, bail};
use clap::{CommandFactory, Parser, Subcommand, ValueHint};
use clap_complete::Shell;
use crossterm::{
    event::{
        DisableMouseCapture, EnableMouseCapture, Event as TermEvent, EventStream, KeyEventKind,
    },
    execute,
};
use futures_util::StreamExt;
use ratatui::DefaultTerminal;
use tokio::{sync::mpsc, time::MissedTickBehavior};

use crate::{
    app::{App, Command},
    docker::DockerHub,
    event::Event,
    system::KillRequest,
};

const EVENT_BUFFER: usize = 1024;

/// ホストとDockerコンテナを1画面で監視するTUIシステムモニター
#[derive(Parser)]
#[command(version, args_conflicts_with_subcommands = true)]
struct Cli {
    #[command(subcommand)]
    subcommand: Option<CliCommand>,

    /// 接続するDockerホスト。複数指定可（local, unix://, tcp://, ssh://user@host）
    #[arg(short = 'H', long = "host", default_value = "local", value_hint = ValueHint::Other)]
    hosts: Vec<String>,

    /// 停止中のコンテナも表示する
    #[arg(short, long)]
    all: bool,

    /// Dockerに接続せず、ホストだけを監視する
    #[arg(long)]
    no_docker: bool,

    /// プロセスを親子関係のツリーで表示する
    #[arg(short, long)]
    tree: bool,

    /// プロセスのアイコンを表示しない（Nerd Fontがない端末向け）
    #[arg(long)]
    no_icons: bool,

    /// ホストの更新間隔（ミリ秒、250以上）
    #[arg(short, long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(250..), value_hint = ValueHint::Other)]
    interval: u64,
}

#[derive(Subcommand)]
enum CliCommand {
    /// シェルの補完スクリプトを出力する
    Completion {
        /// 対象のシェル
        shell: Shell,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Some(CliCommand::Completion { shell }) = cli.subcommand {
        clap_complete::generate(shell, &mut Cli::command(), "mktop", &mut stdout());
        return Ok(());
    }
    if !stdout().is_terminal() {
        bail!("mktop must run in a terminal");
    }
    let hosts = if cli.no_docker { Vec::new() } else { cli.hosts };

    let (events_tx, events) = mpsc::channel(EVENT_BUFFER);
    let (kill_tx, kill_rx) = std_mpsc::channel();
    let interval = Duration::from_millis(cli.interval);
    let system_events = events_tx.clone();
    std::thread::spawn(move || system::run(interval, kill_rx, system_events));
    let hub = DockerHub::spawn(&hosts, events_tx);
    let mut app = App::new(hosts, cli.all);
    app.is_tree = cli.tree;
    app.has_icons = !cli.no_icons;

    let terminal = ratatui::init();
    let restore_terminal = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        restore_terminal(info);
    }));
    execute!(stdout(), EnableMouseCapture)?;
    let result = run(terminal, app, hub, events, kill_tx).await;
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

async fn run(
    mut terminal: DefaultTerminal,
    mut app: App,
    mut hub: DockerHub,
    mut events: mpsc::Receiver<Event>,
    kill_tx: std_mpsc::Sender<KillRequest>,
) -> Result<()> {
    let mut input = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut shutdown = std::pin::pin!(shutdown_signal());
    loop {
        terminal.draw(|frame| ui::draw(frame, &mut app))?;
        let command = tokio::select! {
            event = input.next() => match event {
                Some(Ok(TermEvent::Key(key))) if key.kind != KeyEventKind::Release => app.on_key(key),
                Some(Ok(TermEvent::Mouse(mouse))) => {
                    app.on_mouse(mouse);
                    None
                }
                Some(Ok(_)) => None,
                Some(Err(error)) => return Err(error.into()),
                None => Some(Command::Quit),
            },
            Some(event) = events.recv() => {
                app.on_event(event);
                for _ in 0..EVENT_BUFFER {
                    match events.try_recv() {
                        Ok(event) => app.on_event(event),
                        Err(_) => break,
                    }
                }
                None
            }
            _ = tick.tick() => app.on_tick(),
            _ = &mut shutdown => Some(Command::Quit),
        };
        match command {
            None => {}
            Some(Command::Quit) => return Ok(()),
            Some(Command::Kill(request)) => kill_tx.send(request)?,
            Some(Command::Container { key, name, action }) => hub.act(key, name, action),
            Some(Command::FetchTop(key)) => hub.fetch_top(key),
            Some(Command::OpenLogs { key, session }) => hub.open_logs(key, session),
            Some(Command::CloseLogs) => hub.close_logs(),
        }
    }
}

#[cfg(unix)]
async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) {
        (Ok(mut terminate), Ok(mut hangup)) => {
            tokio::select! {
                _ = terminate.recv() => {}
                _ = hangup.recv() => {}
            }
        }
        _ => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() {
    std::future::pending().await
}

#[cfg(test)]
mod tests {
    use clap::ValueEnum;

    use super::*;

    #[test]
    fn completion_scripts_cover_the_options() {
        for shell in Shell::value_variants() {
            let mut script = Vec::new();
            clap_complete::generate(*shell, &mut Cli::command(), "mktop", &mut script);
            let script = String::from_utf8(script).unwrap();
            assert!(script.contains("no-docker"), "{shell}");
        }
    }

    #[test]
    fn completion_does_not_mix_with_the_monitor_options() {
        assert!(Cli::try_parse_from(["mktop", "completion", "zsh"]).is_ok());
        assert!(Cli::try_parse_from(["mktop", "--all", "completion", "zsh"]).is_err());
    }
}
